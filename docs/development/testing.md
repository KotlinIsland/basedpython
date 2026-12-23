# testing a change

the test suite is `cargo nextest run`, and `AGENTS.md` at the root of the repository says how to run
part of it. this page is about the tools beside it

## landing a change

`scripts/landing.py` runs every check a commit has to pass before it lands: the suite on python 3.13,
the native crates on 3.14, `cargo hawk`, clippy, `cargo-doc`, `generate-all` and the quick ones

```sh
BY_HAWK_DIR=~/hawk uv run scripts/landing.py
uv run scripts/landing.py --clean
```

`BY_HAWK_DIR` is the directory holding the `cargo-hawk` of the release ci runs. it can be left out
where that one is on the `PATH`

a check that passes is remembered for the exact tree it ran on, so running the script again after a
failure, a crash or a reboot repeats only what has not passed. a commit that changes any file starts
over. the checkout has to be clean, and a check that leaves it otherwise fails

a test that fails in the suite is run again by itself:

- **known to fail here**: it fails, and `scripts/known_test_failures.toml` says why. one that is
    listed and passes is reported, so that it is taken off
- **passes alone**: it lost a race with the rest of the suite, or with the machine. it is listed and
    does not fail the run
- **fails alone**: the run fails

`--clean` deletes what the checks built, which is tens of gigabytes, and nothing else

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
