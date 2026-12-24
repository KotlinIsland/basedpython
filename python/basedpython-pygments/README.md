# basedpython-pygments

a [pygments](https://pygments.org) lexer for
[basedpython](https://kotlinisland.github.io/basedpython/), a python-like language that transpiles
to python

```sh
pip install basedpython-pygments
```

pygments finds the lexer once the package is installed. it answers to the names `by` and
`basedpython`, and to files ending in `.by` and `.byi`:

```sh
pygmentize -l by main.by
```

a documentation tool that highlights with pygments, such as mkdocs or sphinx, then highlights
code blocks marked `by`

## working on the lexer

the lexer is in the basedpython repository, under `python/basedpython-pygments`, and
`scripts/check_by_lexer.py` checks it against every `by` code block in the documentation. to see
the documentation with it, run this at the repository root:

```sh
uv sync --group basedpython-docs --no-install-project
uv run --no-sync zensical serve
```

to publish a new version:

1. change `version` in `pyproject.toml`, then run `uv lock` at the repository root
1. once that is on `main`, run the `Publish basedpython-pygments` workflow from `main`
