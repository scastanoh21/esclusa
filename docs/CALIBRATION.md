# Calibration against fixed FIFO

**Keep admission fixed.** Both offline traces finished 390 ms sooner under predicted reservations, but unexpected peaks consumed the protected margin. The daemon still permits one heavy operation and only displays predictions.

| Trace | Policy | Completion (ms) | Minimum headroom (MiB) | Sum of absolute errors (MiB) | Largest shortfall (MiB) |
| --- | --- | ---: | ---: | ---: | ---: |
| Cold Cargo | Fixed | 2400 | +146 | 16330 | 1080 |
| Cold Cargo | Predicted | 2010 | −1904 | 13850 | 3560 |
| Incremental rustc | Fixed | 900 | +746 | 6220 | 480 |
| Incremental rustc | Predicted | 510 | −1454 | 3980 | 2720 |

Each run underestimated one job. Its shortfall was also the maximum resident memory outside reservations. Every launch had a grant, every job finished and neither policy launched a duplicate. Negative headroom measures how far available memory fell below the 2048 MiB margin.

## Reproduce the comparison

Run `cargo test --locked --test calibration` from the repository root. [The test](../tests/calibration.rs) drives the production decision function with monotonic time and fresh samples. Each policy starts with 11671 MiB total and 8394 MiB available. The simulator allows two active jobs to expose overlap. Each job holds its full actual peak until completion. There is no background load or kernel pressure simulation.

At each timestamp, release completed jobs, record their observations, process arrivals in order and evaluate the FIFO head. The test reconstructs the history from prior completions at every decision. The model uses the fixed 5120 MiB until three samples are available, then the nearest-rank 90th percentile plus 20% rounded up. Duration uses the nearest-rank median. The live estimator retains 32 samples per profile and mode on each host.

## Cold Cargo

Start with empty history.

| Submit ms | ID | Profile | Mode | Actual peak MiB | Duration ms | Note |
| ---: | ---: | --- | --- | ---: | ---: | --- |
| 0 | 1 | Cargo | Cold | 2000 | 600 | cold fallback |
| 10 | 2 | Cargo | Cold | 2200 | 500 | cold fallback |
| 20 | 3 | Cargo | Cold | 2100 | 400 | cold fallback |
| 1500 | 4 | Cargo | Cold | 2050 | 400 | first adaptive estimate (3 samples) |
| 1510 | 5 | Cargo | Cold | 2000 | 300 | overlaps job 4 under prediction |
| 1520 | 6 | Cargo | Cold | 6200 | 200 | unexpected peak |

Job 6 starts at 1810 ms in the prediction run. Its estimate uses completed jobs 1, 2, 3 and 5. Job 4 is still consuming 2050 MiB when job 6 consumes 6200 MiB, leaving just 144 MiB available.

## Incremental rustc

Seed the history with these measurements.

| Peak MiB | Duration ms |
| ---: | ---: |
| 2100 | 250 |
| 2300 | 350 |
| 2200 | 300 |
| 2400 | 400 |

| Submit ms | ID | Profile | Mode | Actual peak MiB | Duration ms | Note |
| ---: | ---: | --- | --- | ---: | ---: | --- |
| 0 | 1 | Rustc | Incremental | 2200 | 400 | warm history |
| 10 | 2 | Rustc | Incremental | 2300 | 300 | overlaps job 1 under prediction |
| 20 | 3 | Rustc | Incremental | 5600 | 200 | unexpected peak |
| 25 | 2 | Rustc | Incremental | 2300 | 300 | duplicate submission, ignored |

The predicted run starts job 3 at 310 ms after job 2 finishes. Its estimate uses the four initial samples and job 2. Job 1 still holds 2200 MiB. The unexpected 5600 MiB peak leaves 594 MiB available. Both policies ignore the second submission of ID 2.
