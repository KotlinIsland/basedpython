# basedpython: sentinel declarations

`sentinel NAME` declares a module-level sentinel. it lowers to `NAME = sentinel("NAME")`, the
builtin of [PEP 661](https://peps.python.org/pep-0661/), on python 3.15 and later, and to
`NAME = Sentinel("NAME")` from `typing_extensions` before it. ty treats the declared target as
unknown — the declaration is accepted without diagnostics and does not require a value

```toml
[environment]
python-version = "3.12"
```

## simple

```by
sentinel MISSING
```

## multiple in same module

```by
sentinel MISSING
sentinel UNSET
```

## not a name reference

the `sentinel` keyword is not a name lookup — there is no spurious "undefined name" diagnostic

```by
sentinel A
```
