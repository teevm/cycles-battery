# cycles-battery

Self-hosted on-chain cycles battery for Internet Computer canisters. The `battery` canister uses DFINITY's [`canfund`](https://github.com/dfinity/canfund) crate to poll cycle balances and top targets up from its own cycle balance. Funding is **0% fee**: operators top the battery up with `icp canister top-up` / `deposit_cycles`. The battery never mints cycles from ICP and never talks to CycleOps.

Initial production targets:

| Name | Canister ID |
| --- | --- |
| `teevm` | `tacke-5iaaa-aaaay-aae4q-cai` |
| `ledger` | `thdmq-qqaaa-aaaay-aae4a-cai` |
| `signer` | `7rqb7-fqaaa-aaaay-aafsa-cai` |

## Architecture

```
                 icp canister top-up
                         |
                         v
                 +---------------+
                 |    battery    |  mutable, controller-managed
                 |  canfund poll |
                 | deposit_cycles|
                 +-------+-------+
                         |
          +--------------+---------------+
          |                              |
          v                              v
   management canister            status_proxy
   canister_status                canister_status
   (battery is controller,        (read-only, blackholed)
    status viewer, or public)
          |                              |
          +--------------+---------------+
                         v
              teevm / signer / ledger
```

Two canisters ship from this repo:

- **`battery`**: registers targets, stores funding rules in stable memory, runs a timer, and deposits cycles. Controllers can register, update, remove, pause, resume, change battery config, and query `status`. `wallet_receive` remains public so anyone can deposit cycles.
- **`status_proxy`**: forwards `canister_status` and `canister_status_batch` to the management canister. It has no upgrade, stop, delete, settings, or funding methods. Optional init args `allowed_callers` restrict who may query status. After the module hash is verified, remove every controller.

`canfund`'s `FetchCyclesBalanceFromCanisterStatus` reads the management-canister `canister_status` shape. Direct mode calls `aaaaa-aa`. Proxy mode calls a configured proxy (this repo's `status_proxy`, or an existing blackhole such as `e3mmv-5qaaa-aaaah-aadma-cai`) with the same method and argument.

Observed balances are freeze-adjusted the same way `canfund` does: `cycles - idle_cycles_burned_per_day * freezing_threshold / 86400`. A target is topped up when that spendable balance is at or below `min_cycles`.

## Trust assumptions

### Direct management mode (`fetcher = DirectManagement`)

The battery calls `aaaaa-aa.canister_status` itself.

The management canister returns cycle balances only when the **caller** is allowed to read status:

- the battery is a controller of the target, or
- the battery is a listed status viewer, or
- the target's `status_visibility` is `public`.

If the battery is a controller, a compromised or buggy battery upgrade could also stop, reinstall, or change settings on that target. Prefer this mode only while the battery remains a tightly controlled canister and the target is still upgradeable by the same operators.

If a target is blackholed with **zero controllers**, default `status_visibility = controllers` makes the balance unreadable to `DirectManagement`. Before removing the last controller, set `status_visibility` to `public` or add the battery as a status viewer. After that grant, `DirectManagement` can still read the target and top it up.

### Status proxy mode (`fetcher = StatusProxy`)

The battery calls `status_proxy.canister_status`. The proxy then calls `aaaaa-aa.canister_status` as itself.

Trust:

- The proxy module hash matches a reproducible build of this repo (or another audited blackhole).
- The proxy has **zero controllers**, so nobody can replace its code.
- The proxy can read the target because it is a controller, a status viewer, or the target status is public.
- The battery is **not** a controller of `teevm`, `signer`, or `ledger`. A battery upgrade cannot mutate those canisters.

A blackholed proxy that is also a controller of a target can still read status, but it cannot upgrade, stop, or delete the target: the proxy exports no such methods, and with zero controllers nobody can add them.

Two target-immutability cases are distinct:

- All human controllers are removed and the blackholed `status_proxy` remains a controller of the target. The proxy can still call `aaaaa-aa.canister_status` because it is a controller. `StatusProxy` monitoring and top-ups continue. The same holds if the target's only controller is the IC blackhole `e3mmv-5qaaa-aaaah-aadma-cai` and the battery queries that blackhole.
- The target itself has **zero controllers**. The proxy is no longer a controller, so `StatusProxy` and `DirectManagement` can read the balance only if `status_visibility` was set to `public`, or the reader was added as a status viewer, **before** the last controller was removed.

If `allowed_callers` is empty, anyone who can call the proxy can read the proxied canister's status, including cycle balance, memory, and environment-variable values, and those calls burn proxy cycles. Before blackholing, pass `allowed_callers = [battery_canister_id]` so only the battery can query status. An empty allowlist remains open for local testing.

## Reproducible `status_proxy` build and blackhole

Pin the toolchain in `rust-toolchain.toml` (Rust 1.91.0, `wasm32-unknown-unknown`) and build from a clean tree:

```bash
./scripts/reproducible-build.sh
```

Record the printed `status_proxy.wasm` SHA-256. After deploy:

```bash
icp canister status status_proxy -e ic
```

Confirm the module hash equals the SHA-256 of the locally built wasm (the IC stores the hash of the installed module bytes). Deploy `battery` first, then install `status_proxy` with `allowed_callers = [battery_id]`. Fund the proxy with a long runway before blackholing. Then blackhole the proxy:

```bash
icp canister settings update status_proxy -e ic --remove-all-controllers
icp canister status status_proxy -e ic
```

`Controllers:` should be empty. From that point the proxy can only answer `canister_status` / `canister_status_batch`.

To let the proxy read a production canister without giving the battery controller rights:

```bash
# Keep existing controllers; add the proxy so it can call canister_status.
icp canister settings update teevm -e production --add-controller <status_proxy_id>
icp canister settings update ledger -e production --add-controller <status_proxy_id>
icp canister settings update signer -e production --add-controller <status_proxy_id>
```

If `signer` will be blackholed with zero controllers, first run:

```bash
icp canister settings update signer -e production --status-visibility public
# or: --add-status-viewer <status_proxy_id>
```

## Build, deploy, upgrade, fund

Install Rust (the pinned toolchain installs automatically) and the [`icp` CLI](https://github.com/dfinity/icp-cli).

```bash
cargo test --locked --workspace --lib
cargo build --locked --workspace --target wasm32-unknown-unknown --release
cargo test --locked -p battery --test pocket_ic -- --test-threads=1
```

Local network:

```bash
icp network start -d
icp deploy battery
icp deploy status_proxy --args "(opt record { allowed_callers = vec { principal \"$(icp canister id battery)\" } })"
icp canister top-up battery --amount 5t
icp canister top-up status_proxy --amount 1t
```

Mainnet (do not run from this change; production deploy is out of scope here):

```bash
icp deploy -e ic battery
icp deploy -e ic status_proxy --args "(opt record { allowed_callers = vec { principal \"$(icp canister id battery -e ic)\" } })"
icp canister top-up battery -n ic --amount 5t
icp canister top-up status_proxy -n ic --amount 1t
```

Upgrade the battery (stable memory keeps targets, rules, pause state, last observations, and recent errors):

```bash
icp deploy battery --mode upgrade
```

`status_proxy` is upgraded only **before** it is blackholed. After `--remove-all-controllers`, it is immutable.

## Register `teevm`, `signer`, and `ledger`

Replace `<status_proxy_id>` with the deployed proxy. Thresholds below are starting points; raise them if a canister's freeze-adjusted balance sits near the freezing threshold.

```bash
icp canister call battery register_target '(
  record {
    canister_id = principal "tacke-5iaaa-aaaay-aae4q-cai";
    poll_interval_secs = 3600 : nat64;
    min_cycles = 1_000_000_000_000 : nat;
    top_up = variant { TargetBalance = 3_000_000_000_000 : nat };
    fetcher = variant { StatusProxy = principal "<status_proxy_id>" };
    max_cycles_per_window = opt record { max_cycles = 5_000_000_000_000 : nat; window_seconds = 86400 : nat64 };
  }
)' -e ic

icp canister call battery register_target '(
  record {
    canister_id = principal "thdmq-qqaaa-aaaay-aae4a-cai";
    poll_interval_secs = 3600 : nat64;
    min_cycles = 1_000_000_000_000 : nat;
    top_up = variant { TargetBalance = 3_000_000_000_000 : nat };
    fetcher = variant { StatusProxy = principal "<status_proxy_id>" };
    max_cycles_per_window = opt record { max_cycles = 5_000_000_000_000 : nat; window_seconds = 86400 : nat64 };
  }
)' -e ic

icp canister call battery register_target '(
  record {
    canister_id = principal "7rqb7-fqaaa-aaaay-aafsa-cai";
    poll_interval_secs = 3600 : nat64;
    min_cycles = 500_000_000_000 : nat;
    top_up = variant { TargetBalance = 2_000_000_000_000 : nat };
    fetcher = variant { StatusProxy = principal "<status_proxy_id>" };
    max_cycles_per_window = opt record { max_cycles = 3_000_000_000_000 : nat; window_seconds = 86400 : nat64 };
  }
)' -e ic

# status_proxy funding:
# DirectManagement calls aaaaa-aa.canister_status as the battery canister.
# After status_proxy is blackholed with zero controllers, DirectManagement
# cannot read the proxy's status. Keep a long cycle runway on the proxy, or
# leave a read-only status controller, or register the proxy with StatusProxy
# pointing at itself so the proxy reads its own status.
icp canister call battery register_target '(
  record {
    canister_id = principal "<status_proxy_id>";
    poll_interval_secs = 3600 : nat64;
    min_cycles = 200_000_000_000 : nat;
    top_up = variant { TargetBalance = 1_000_000_000_000 : nat };
    fetcher = variant { StatusProxy = principal "<status_proxy_id>" };
    max_cycles_per_window = null;
  }
)' -e ic

icp canister call battery status --query -e ic
```

Pause or resume automation:

```bash
icp canister call battery pause -e ic
icp canister call battery resume -e ic
```

## Battery interface

Controller-only methods: `register_target`, `update_target`, `remove_target`, `pause`, `resume`, `set_config`, and `status`.

Controller-only query: `status` returns the battery cycle balance, paused flag, config, each target's rules, last observed balance and timestamp, last top-up amount and timestamp, last error, and a bounded list of recent errors.

`wallet_receive` is the remaining public method. It accepts cycles attached to the call. Day-to-day funding is `icp canister top-up battery --amount <cycles>`.

If the battery balance cannot cover a top-up while keeping `min_battery_cycles` in reserve, the round records an error and leaves the target unchanged. Unreachable targets likewise record an error and do not stop the timer. Optional `max_cycles_per_window` clamps or skips deposits so one target cannot drain a shared battery down to the reserve.
