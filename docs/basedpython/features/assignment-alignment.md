# assignment alignment

the formatter lines up the `=` of consecutive assignments:

```by
alpha      = 1
beta      += 2
gamma: int = 3
```

every kind of assignment is aligned:

```by
name            = "a"
count          += 1
total: int      = 0
first, second   = 1, 2
[third, fourth] = 3, 4
*head, tail     = [1, 2, 3]
matrix[0]       = 5
let declared    = 6
```

an augmented assignment is padded before its operator, so the `=` of `//=` is in the
same column as a plain `=`. a chained `a = b = 1` aligns its last `=`:

```by
chained = also              = 1
deep = chain = of = targets = 2
plain                       = 3
```

## runs

consecutive assignments form a run, and each run is aligned on its own. a run ends at

- an empty line that is still there after formatting
- a statement that isn't an assignment, including a bare annotation such as
    `declared: int`
- a statement with formatting suppressed by `# fmt: off` or `# fmt: skip`, which is
    printed as written

a comment on its own line doesn't end a run. put a blank line above it to
start a new one:

```by
alpha = 1
# still the same run
beta  = 2

gamma       = 1
much_longer = 2
```

the body of a nested function or class is aligned separately from the code around it

## which assignments are left out

these are left out of their run, and the assignments around them still line up with
each other:

- an assignment whose left side is split over several lines
- an assignment whose left side is so long that aligning the others with it would leave
    no room for their values

## configuration

alignment is on by default, in both `.py` and `.by` files. black does not do this. to
turn it off:

```toml
[tool.basedpython.format]
assignment-alignment = "disabled"
```

the lint rule `E221` (`multiple-spaces-before-operator`) reports the padding, and its fix
removes it. `by format` warns when that rule and alignment are both on, so disable one
of them
