# basedpython

advanced python tooling, and a python-like language that transpiles to pure
python: sum types, extensions, optional chaining, intersection types and
tracked exceptions, lowered to files any python tool can read

- **a python type checker with framework support**: pydantic, sqlalchemy,
    pytest and django are checked with the types they have at runtime
- **basedpython, a python-like language that builds into python wheels**
- **native compilation** of `.by` files into python extension modules
- **a language server, formatter and linter** for both `.py` and `.by` files

```by
enum class Shape:
    case Circle(radius: int)
    case Rect(width: int, height: int)

    def area(self) -> int:
        return match self:
            case Shape.Circle(r):
                3 * r * r
            case Shape.Rect(w, h):
                w * h

extension list[Element: Shape]:
    def first_circle(self) -> Shape.Circle?:
        for shape in self:
            if shape is Shape.Circle:
                return shape
        return None

def stats(shapes: list[Shape]) -> (count: int, total: int):
    return (len(shapes), sum(s.area() for s in shapes))

def main():
    let shapes = [Shape.Circle(1), Shape.Rect(2, 3)]
    let summary = stats(shapes)
    print(f"{summary.count} shapes, {summary.total} total")
    print(shapes.first_circle()?.radius ?? 0)
```

## installation

install `by` and `buff` with [uv](https://docs.astral.sh/uv/):

```sh
uv tool install basedpython
```

pre-releases, and wheels for more architectures, are on
[basedpython's own package index](https://kotlinisland.github.io/basedpython/getting-started/#pre-releases-and-other-architectures)

without uv, install the latest release from github:

```sh
# macos and linux
curl -LsSf https://github.com/KotlinIsland/basedpython/releases/latest/download/basedpython-installer.sh | sh
```

```powershell
# windows
powershell -ExecutionPolicy ByPass -c "irm https://github.com/KotlinIsland/basedpython/releases/latest/download/basedpython-installer.ps1 | iex"
```

then write a `.by` file and run it:

```sh
echo 'print("hello")' > main.by
by run main
```

to add basedpython to a project, with the build backend, see [installation](https://kotlinisland.github.io/basedpython/getting-started/#as-a-python-package)

## documentation

[kotlinisland.github.io/basedpython](https://kotlinisland.github.io/basedpython/)

## acknowledgements

basedpython is built on Astral's [Ruff](https://github.com/astral-sh/ruff) and
[ty](https://github.com/astral-sh/ty). none of this would exist without the work
of the Astral team and the wider ruff and ty community
