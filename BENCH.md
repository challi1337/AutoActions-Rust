# Benchmarks — before / after

Machine: Windows 11, 2 displays.
Original: AutoActions 1.11.2 x64 (left running throughout).

## Size

| | Original | Rust |
|---|---|---|
| Install | 209 MB, 513 files | 336 KB single exe |

## Memory (idle)

| | Working set | Private |
|---|---|---|
| Original | 255–260 MB | 164–180 MB |
| Rust daemon | 6.8 MB | 1.28 MB |

→ ~37× less working set, ~128× less private memory.

## HDR switch

| Measurement | Original (DLL via PowerShell P/Invoke) | Rust |
|---|---|---|
| `Get` (global/per-path) | 43.9 µs/call | 36.8–47.9 µs/call |
| `Set` flip, single call, no verify | 586.82 ms (on), 643.07 ms (off) | — |
| `Set` + read-back verified | n/a (fixed 100 ms sleep after) | 436.9 ms (on), 676.0 ms (off) |

Notes: get latency is the same order (both are one `DisplayConfigGetDeviceInfo`
per path; Rust's includes full path re-enumeration per call — a cache would
close the gap). Set timing is dominated by the driver applying HDR
asynchronously; Rust's number includes polling until the state is observed.
The original additionally paid a 100 ms `Thread.Sleep` on every HDR action.

## Startup

Rust `hdr get` (process start + enumeration + query): 51.4 ms.

## Reproduce

```
rust/target/release/autoactions.exe bench-hdr --calls 2000 --flip   # restores original state
rust/target/release/autoactions.exe check-config <path>
```

Original numbers were measured with a PowerShell P/Invoke harness against
`HDRController.dll` from the original 1.11.2 install (flip test restored
state in `finally`).
