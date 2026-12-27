# testing a change

the test suite is `cargo nextest run`, and `AGENTS.md` at the root of the repository says how to run
part of it. this page is about the tools beside it

## landing a change

`scripts/landing.py` runs every check a commit has to pass before it lands: the tests, `cargo hawk`,
clippy, `cargo-doc`, `generate-all` and the quick ones. the tests run on python 3.15, apart from
those of compiled modules, which run on 3.14. the packages the tests import are installed, as
`uv.lock` has them, into environments the script makes

```sh
BY_HAWK_DIR=~/hawk uv run scripts/landing.py
BY_HAWK_DIR=~/hawk uv run scripts/landing.py --no-rebase
uv run scripts/landing.py --clean
```

`BY_HAWK_DIR` is the directory holding the `cargo-hawk` of the release ci runs. it can be left out
where that one is on the `PATH`

the tests include the mdtests that type check against real libraries, such as django and pydantic.
`uv` installs what they need, as the lock file beside each of them has it, so the first run needs the
network

a check that passes is remembered for the exact tree it ran on, so running the script again after a
failure, a crash or a reboot repeats only what has not passed. a commit that changes any file starts
over. the checkout has to be clean, and a check that leaves it otherwise fails

runs in several worktrees of one repository take turns. the quick checks start right away, and then
one run at a time goes through its slow checks while the others wait, in the order they got that far.
a run that is waiting prints the checkout and the process of each run ahead of it. one that ends or
is killed gives up its place, and one that is suspended keeps it. a separate clone has a queue of its
own

`main` only takes a branch it can be fast-forwarded to, and moves each time a run ahead lands. so a
run whose turn it is first rebases its branch onto the local `main`, if `main` has commits the branch
lacks. it then runs every check on the result, the quick ones too, without giving up its turn. a
rebase that conflicts is undone, and the run gives up its turn and fails. the script never moves
`main` and never pushes

`main` can still move while the checks run. the script says so when it ends, and running it again
rebases and checks the branch again. the next run in the queue starts seconds after one ends, and
only sees what `main` has by then, so land a branch as soon as its run has passed

`--no-rebase` checks the branch as it is. a detached HEAD needs it, and so does a branch with a merge
commit that `main` does not have, because a rebase would take the merge apart. the script refuses
both without it, before anything waits

a test that fails in the suite is run again by itself:

- **known to fail here**: it fails, and `scripts/known_test_failures.toml` says why. one that is
    listed and passes is reported, so that it is taken off
- **passes alone**: it lost a race with the rest of the suite, or with the machine. it is listed and
    does not fail the run
- **fails alone**: the run fails. where the libraries of an mdtest could not be installed, the script
    says so, and why

`--clean` deletes what the checks built, which is tens of gigabytes, and nothing else

## comparing one program compiled and interpreted

`scripts/native_probe.py` takes a directory holding a `probe.py` and the modules or the project it
imports. it compiles all of it but the probe, runs the probe over the compiled modules and over
their python, and compares standard output and exit status:

```sh
uv run scripts/native_probe.py DIRECTORY --by target/debug/by --python python3.13 --python python3.14
```

`--by` can be repeated too, to compare a change with the build before it. the output names the
modules that answered from an extension, and a probe that reached none fails, as does one that was
killed or ran out of time on either side. what a failure ran is kept, and its path printed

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
