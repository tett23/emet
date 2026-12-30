# Results of the trials of the evaluation IR (2026-12-30)

The write-up is `docs/research/2026-12-30-evaluation-ir-trials.md` on the branch `docs/research-ir-2026-12-30`.

- `replays.txt`: replays of recorded host calls, in G instructions. `t5` has trials 1-5, `t6` 1-6, `t8` 1-8, `t9` 1-9, `t10` 1-8 and 10. The brackets list the trials that `EMET_TRIALS` turned on; `diff` counts the responses that differ from the record.
- `counts/`: the steps that each book executes, by kind, pair, and triple.
- `builds/`: interleaved golem builds. `emt1` has the trials off, and `emt8` has trials 1-8. The line after each build is the hash of its output.
- `tests/`: the integration tests that ran. `rc=143` marks a test that was stopped, not one that failed.
- `tools/`: the scripts. They hold absolute paths of a temporary directory, and they need recordings and copies of the books, which are gone.

The replays of the baseline (the trials off in `replay-t1`) are only in the write-up. The recordings, the binaries, and the raw profiles are not kept here.
