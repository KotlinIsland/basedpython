# the project server

when an editor's [language server](editor.md) has the project open, `by check` can use its results
instead of checking again. this is faster on a large project

```console
$ by check
using project server information
All checks passed!
```

the message is written to stderr

## setting it up

the language server has to check the whole project. by default it only checks open files, so set this
in the editor:

```json
{ "ty.diagnosticMode": "workspace" }
```

the editor then also lists the errors of files that are not open

## when it is not used

the results are the same as those of a full check. when they could differ, `by check` runs the full
check and shows no message. that happens when:

- the server is a different build of `by`
- the configuration differs. flags such as `--python-version` and `--error-on-warning` are part of the
    configuration, so a check with one of them always runs in full
- the python environment differs
- a file that is open in the editor has unsaved changes, or a notebook is open
- edits keep interrupting the server's check
- the server does not respond in time. a server that does not accept the request is given up on after a
    few seconds, and one that accepts it has two minutes to answer
- `-v` is used

the server is never asked when `--watch`, `--fix`, `--add-ignore` or `--no-server` is used, or when paths
are given

files are read from disk, so changes the editor has not noticed, such as those of a `git checkout`, are
included

to see why the server was not used, turn on its log. `-v` does not work for this, because it is itself a
reason not to use the server:

```console
$ TY_LOG=ty=debug by check
```

## turning it off

`--no-server` runs the full check:

```console
$ by check --no-server
```

`BY_NO_PROJECT_SERVER=1` does the same. set for the language server, it stops the server from accepting
requests from `by check`

## security

the server listens on a loopback port. it writes the port and a random secret to a directory in the
user's cache that only the user can read, and it does not respond to requests without the secret
