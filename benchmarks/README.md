# Python vs Rust benchmark

Measured on this laptop on 2 December 2026 with Niri 26.04, Python 3.14.10 and an optimized Rust 1.100.0 build. CPU: Intel Core i5-8350U, `powersave` governor; this was a busy interactive desktop, not a controlled benchmark machine. Treat these as observations, not guarantees.

| Measurement | Python | Rust | Notes |
| --- | ---: | ---: | --- |
| CLI startup, median / p95 | 200.74 / 269.95 ms | 3.99 / 5.82 ms | No arguments; prints usage and exits |
| Live Niri status, median / p95 | 244.07 / 311.56 ms | 60.60 / 85.96 ms | Launch client, query separate daemon and real Niri; read-only |
| Simulated Extend, median / p95 | 1461.28 / 1771.85 ms | 1324.70 / 1911.31 ms | Includes fake Niri subprocesses and preference writes; not a real monitor-switch timing |
| Daemon RSS | 15,532 KiB | 2,944 KiB | Single resident-set sample; includes shared pages |
| Idle daemon CPU | 2.0% | 1.8% | 15-second sample, including CPU of waited-for Niri child processes; too short/noisy to establish a meaningful difference |
| Code size | 15,202 bytes | 872,224 bytes | Python controller source vs unstripped Rust executable; Python interpreter and dependencies excluded |

The faster Rust client substantially reduces process startup and status-query latency in this run. The simulated Extend median improved by about 9%, while its p95 was worse; fake subprocess overhead and desktop load dominate this short sample. This does **not** measure real output switching, video capture latency, frame rate, GPU use or energy consumption. Both versions use the same `wl-mirror` for Duplicate.

## Reproduce

From this repository inside a Niri session:

```sh
cargo build --release --locked
python3 benchmarks/compare.py --samples 30 --switch-samples 12 --idle-seconds 15
```

The script obtains the Python reference from commit `4be469d`, alternates implementation order, warms up the daemons, and uses isolated temporary runtime and configuration directories. Real Niri is queried only for status; simulated switching uses the same fake `niri` executable and output data for both implementations. It never changes real monitor settings. JSON output from the run above is in `results.json`.
