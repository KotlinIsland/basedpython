# testing a change

the test suite is `cargo nextest run`, and `AGENTS.md` at the root of the repository says how to run
part of it. this page is about the tools beside it

## sweeping the standard library

each script in `scripts/native-sweeps/` compiles every module of the standard library with a `by`,
or only the modules named after its other arguments, and asks one question of each:

```sh
scripts/native-sweeps/isoimport.sh SCRATCH "$PWD/target/debug/by" "$(which python3.13)" out.tsv
```

`isoimport.sh` imports each module, `isoconstruct.sh` constructs its classes, `cdiff.sh` compares
the C that two builds of `by` write for it. the comment at the top of each script says what it asks.
`out.tsv` gets a row for each module, and `compare.sh` says what moved between two runs

a sweep that finishes writes `out.tsv.complete`, and `compare.sh` reads nothing without one. a sweep
exits with 1 and does not write it when

- a `by` or the python it was given does not run, which it finds out before it starts
- it stopped before the last module
- it exercised no module at all: nothing was built, nothing would import, or no module holds what
    the sweep asks about. a crash counts as exercised
