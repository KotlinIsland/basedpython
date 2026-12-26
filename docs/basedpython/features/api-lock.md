# api lockfile (`api.lock`)

`by generate-api-file` writes the types of a project's public api to a text file,
one record per line. commit the file, and a change to the public api shows up as
changed lines in its diff

```sh
by generate-api-file               # writes api.lock in the project root
by generate-api-file --stdout      # writes to stdout
by generate-api-file -o public.lock
```

the project is the one containing the current directory, or the one `--project`
names. the lockfile is written to its root directory

## example

```python
# shapes.py
class Shape:
    class Corner: ...

    def area(self) -> int: ...

class Box[T]: ...

Corner = Shape.Corner
IntBox = Box[int]
area = Shape.area
```

```text
#api-lock:v=1
#tool:by=0.0.10
#python:default
#modules:1
shapes.Box:c<*T>[]
shapes.Corner:r=shapes.Shape.Corner
shapes.IntBox:r=shapes.Box[builtins.int]
shapes.Shape.Corner:c[]
shapes.Shape.area:d(self:shapes.Shape)->builtins.int
shapes.Shape:c[]
shapes.area:r=shapes.Shape.area
```

## workflow

- commit `api.lock` to version control next to `pyproject.toml`
- in CI, regenerate the lockfile and fail if `git diff --exit-code api.lock`
    is non-empty
- in code review, read the diff of `api.lock` to see the api change

## python version

many typing constructs, such as `Self`, `Required`, `NotRequired` and
`LiteralString`, only resolve on newer python versions, so the same source can
have different lockfiles for 3.10 and 3.13. for a library that supports a range
of versions, generate the lockfile for the lowest one:

```sh
by generate-api-file --python-version 3.10
```

the version is recorded in the lockfile's `#python:` header, and later runs
without `--python-version` keep using it. with no lockfile, or with
`#python:default`, the version is the one the project is checked against. the
command fails when the header names a version `by` cannot read

## in an editor

the language server compares an open `api.lock` with the project, including unsaved
edits, and updates its warnings as you edit:

- `stale-api-lock`, on the first line that is out of date. the quick fix
    *Regenerate api.lock* rewrites the file
- `unreadable-api-lock`, on a `#python:` header naming a python version `by`
    cannot read

both use the python version in the header, and the regenerated text is the same as
the command writes

### what makes a lockfile stale

a lockfile is stale when any line differs, except for the `#tool:by=…` line and line
endings. so upgrading `by` does not make a lockfile stale unless the records or the
format change

## record grammar

the file starts with four header lines:

- `#api-lock:v=1`: the format version
- `#tool:by=0.0.10`: the version of `by` that wrote the file
- `#python:3.13`, or `#python:default` when `--python-version` was never given
- `#modules:12`: the number of modules described. a module with a stub beside its
    source counts once, and is read from the stub

every other line is one record. records are sorted, and the members of a union are
written in a fixed order, so the same source always produces the same bytes

```text
<qualified>:c[<bases>]                       # class
<qualified>:c<tv>[<bases>]                   # generic class
<qualified>:c[<bases>]{<flags>}              # class with flags
<qualified>:d(<params>)-><ret>               # def / method
<qualified>:d{<deco>}<tv>(<params>)-><ret>   # def with decorators / typevars
<qualified>:v=<type>                         # variable / class attribute
<qualified>:v[<quals>]=<type>                # qualified variable
<qualified>:i=<type>                         # instance attribute (via self.x)
<qualified>:i[<quals>]=<type>                # qualified instance attribute
<qualified>:t=<type>                         # type alias
<qualified>:t<tv>=<type>                     # generic type alias
<qualified>:p[<accessors>]=<type>            # property
<qualified>:r=<target>                       # another name for a class/function/alias
<qualified>:m=<module>                       # imported module
```

`<qualified>` is a module's dotted name followed by the names within it,
`pkg.mod.ClassName.method`. something defined inside a function is spelled as
python's `__qualname__` spells it, `pkg.mod.make.<locals>.Made`

`<target>` is the path of the class, function or type alias that an `r` record is
another name for. it can be outside the project (`builtins.dict`,
`dep.Outer.Inner`). a specialized class has its type arguments after it,
`[<type>,...]`

`<tv>` lists the type parameters with their variance: `+T` is covariant, `-T`
contravariant, `*T` bivariant, and plain `T` invariant

`<accessors>` joins on `,`: `getter`, `setter`, `deleter`

`<flags>` joins on `,`: `abstract`, `dataclass`, `enum`, `final`, `named_tuple`,
`protocol`, `typed_dict`

`<deco>` joins on `,`: `abstractmethod`, `async`, `classmethod`,
`deprecated`, `final`, `no_type_check`, `overload`, `override`, `staticmethod`,
`type_check_only`, `type_fn`

`<quals>` joins on `,`: `classvar`, `final`, `initvar`, `notrequired`,
`readonly`, `required`

## where a definition is described

a class, function or type alias is described once, at the path of its definition. a
class's members are described there too. every other public name for it is an `r`
record holding that path, as `Corner`, `IntBox` and `area` are in the
[example](#example)

- a private definition with a public name is described at its own path.
    `Public = _Impl` writes `Public:r=m._Impl` and describes `m._Impl`
- a class made by a call, such as `Q = NamedTuple("P", ...)`, is described at the name
    it is bound to, `m.Q`
- something from outside the project is named and not described: `mapping = dict[str, int]`
    is `r=builtins.dict[builtins.str,builtins.int]`

a name is described with its declared type, or else with the type it is bound to at the
end of its scope. a class statement declares its name, so `A = 1` after `class A` leaves
`m.A` the class. when two class statements have the same name, both are described at that
path

## what's included

- the names in a module's `__all__`
- in a module with no `__all__`, every module-level name that does not start with
    `_`, including imported names, and `__author__`, `__doc__` and `__version__`
- class members that do not start with `_`, and dunder methods
- instance attributes assigned with `self.x = ...` in a method

## what's excluded

- names that start with `_`, other than the ones above and a private definition with a
    public name
- the standard library, installed packages and other code outside the project
- the output of `by build` and `by compile`, wherever it was written

## format versions

`#api-lock:v=` is the version of the record grammar. when `by` writes a different format
from the one a lockfile is in, `by generate-api-file` rewrites the file in its own format
and prints a message, and the editor warns on the format line
