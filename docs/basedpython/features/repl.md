# the repl

`by repl` starts an interactive session. each input is checked, transpiled and run:

```console
$ by repl
>>> let rate = 0.2
>>> def taxed(amount: float) -> float:
...     return amount * (1 + rate)
...
>>> taxed(10.0)
12.0
>>> rate = 0.3
error[invalid-assignment]: read-only symbol `rate` cannot be reassigned
 --> <by-input-4>:1:1
  |
1 | rate = 0.3
  | ^^^^^^^^^^ reassigned here
  |
 ::: <by-input-1>:1:1
  |
1 | let rate = 0.2
  | ---- declared read-only here
```

the session uses the project of the working directory and its interpreter, like
[`by run`](../cli-reference.md#by-run). modules of the project can be imported, and an error in one is
reported at its `.by` line. `--python` selects another interpreter. the session does not start while
the project has check errors

see the [command line reference](../cli-reference.md#by-repl) for all options

## how inputs are checked

an input is checked as if it were added to the end of a module that contains the inputs before it.
names, imports and extensions from earlier inputs are available, and a `let` cannot be assigned again

- an input with check errors does not run. its errors are reported at `<by-input-N>`, where `N` is
    the number of the input
- warnings are not reported
- an input that raises an exception stays part of the session. the names that it assigned before the
    exception keep their values
- a name can be assigned again, declared again with another type, and a function or class can be
    defined again
- a `sealed` class can be subclassed in a later input
- an input that would change the output of an earlier input is refused

there are two differences from `by run`:

- a `from` import runs when it is entered, instead of at the first use of the name
- a `def main` is not called

## starting in a module

`by repl --module app.main` runs a module of the project first, and continues with its names:

```by
# app/main.by
from .helpers import double

let base = 21
answer = double(base)
print(f"answer is {answer}")
```

```console
$ by repl --module app.main
answer is 42
>>> answer + 1
43
>>> base = 1
error[invalid-assignment]: read-only symbol `base` cannot be reassigned
 --> <by-input-2>:1:1
  |
1 | base = 1
  | ^^^^^^^^ reassigned here
  |
 ::: app/main.by:3:1
  |
3 | let base = 21
  | ---- declared read-only here
```

the module runs as `__main__`. its `def main` is not called, and can be called with `main()`

`--module` also accepts the path of a file. the file then runs as a script that is not in a package,
so a relative import in it raises `ImportError`

the session does not start when the project does not have the module

## what is printed

the value of each expression statement in an input is printed, as in python's repl. this includes
both values of `1; 2`, and an expression in a loop, but not one in a function

an exception prints a traceback. it shows the line of the input, or of the `.by` file:

```console
>>> def ratio(a: int, b: int) -> float:
...     return a / b
...
>>> ratio(1, 0)
Traceback (most recent call last):
  File "<by-input-2>", line 1, in <module>
    ratio(1, 0)
    ~~~~~^^^^^^
  File "<by-input-1>", line 2, in ratio
    return a / b
ZeroDivisionError: division by zero
```

## typing input

a line that completes a statement runs when you press enter. a compound statement, such as a `def`,
runs after a blank line

to enter code with blank lines in it, paste it. pasted text is one input

while a program runs, `input()` reads the lines you type

## interrupting and exiting

- ctrl-c cancels the input that you are typing, or raises `KeyboardInterrupt` in the one that is
    running. the session continues
- ctrl-d ends the session

the exit status is 0, or the value given to `sys.exit`. when a signal ends the interpreter, it is 128
plus the number of the signal, such as 143 for `SIGTERM`

when the standard input is not a terminal, no prompts are printed
