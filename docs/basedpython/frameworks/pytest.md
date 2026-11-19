# pytest support

basedpython understands pytest's fixture system. fixture parameters are typed from the fixtures they request, and tests using basedpython features work at runtime.

## what works

### fixtures and dependency injection

- fixture parameters resolve correctly by name
- an unannotated parameter takes the fixture's type, so the body sees `int` rather than `Unknown` for a fixture returning `int` — no annotation needed just to get checking
- fixture type mismatches are caught: if a test requests `db: Database` but the fixture provides `Connection`, you'll get a type error
- builtin fixtures: `tmp_path`, `monkeypatch`, `capsys`, `tmp_path_factory`, and others from pytest's stubs all have their correct types
- yield fixtures: `Iterator[T]` and `Generator[T, ...]` unwrap to `T`
- async fixtures: `AsyncIterator[T]` unwraps to `T`
- fixture shadowing: fixtures in the current module take precedence over conftest
- fixture name overrides: `@pytest.fixture(name="custom_name")`

### test parametrization

- `@pytest.mark.parametrize` checks arity and can validate literal parameter values
- basedpython enum variants work as parametrize values

### transpilation compatibility

- fixture functions written in `.by` work correctly: decorators survive, parameter names survive, type injection works at runtime
- `yield` fixtures transpose correctly
- `?:` and other basedpython features work inside test bodies and fixtures
- under `by run pytest`, every line of a `.by` test module or `conftest` runs as that line of the `.by` — its top level, class bodies, comprehensions and lambdas as much as its tests — with pytest's assertion rewriting intact, so a failure is reported, and a debugger stops at a breakpoint, at the line as written

## limitations and workarounds

### plugin-provided fixtures

third-party pytest plugins that inject fixtures via entry points aren't discovered. builtin fixtures work, but plugin fixtures like `django_db` or `flask_app` won't be recognized by the type checker, so an unannotated parameter requesting one stays `Unknown`.

**workaround:** annotate the parameter explicitly:

```by
# from pytest-django, not recognized by the checker
def test_user(db: DjangoDatabase):
    user = User.objects.create(name="Alice")
    assert user.id is not None
```

### dynamic parametrize arguments

when parametrize uses dynamic values (not literal strings or values), the checker can't validate them. static arity and value checks only apply to literal arguments.

## required setup

pytest has inline type stubs, so there's no additional setup. just install pytest.

## examples

basic fixture:

```by
import pytest
from pathlib import Path

@pytest.fixture
def temp_file(tmp_path: Path) -> Path:
    file = tmp_path / "test.txt"
    file.write_text("hello")
    return file

def test_read_file(temp_file: Path) -> None:
    content = temp_file.read_text()
    assert content == "hello"
```

fixture with setup and teardown:

```by
@pytest.fixture
def database() -> Iterator[Database]:
    db = Database(":memory:")
    db.connect()
    yield db
    db.close()

def test_query(database: Database) -> None:
    result = database.query("SELECT 1")
    assert result is not None
```

parametrization:

```by
@pytest.mark.parametrize("x,y,expected", [
    (2, 3, 5),
    (0, 0, 0),
    (-1, 1, 0),
])
def test_add(x: int, y: int, expected: int) -> None:
    assert x + y == expected
```

conftest with multiple fixtures:

```by
# conftest.py
import pytest

@pytest.fixture
def api_client() -> ApiClient:
    return ApiClient(base_url="http://localhost:8000")

@pytest.fixture
def authenticated_client(api_client: ApiClient) -> ApiClient:
    api_client.authenticate("token")
    return api_client

# test_api.py
def test_list_users(authenticated_client: ApiClient) -> None:
    users = authenticated_client.get("/users")
    assert len(users) > 0
```

## collection conventions

basedpython recognizes the default pytest conventions:

- test files: `test_*.py` or `*_test.py`
- test functions: `test_*` at module scope

custom collection configs in `pytest.ini` or `pyproject.toml` aren't read yet, so stick to the defaults for full checking.

## running tests

`by run --in-place pytest` runs the tests where they are. a `.by` test module is
collected as the `.py` it transpiles to would be, its node id is its `.by` path, and
pytest's cache is the project's, so `--lf` works across runs:

```sh
by run --in-place pytest
by run --in-place pytest tests/test_calc.by::test_add
by run --in-place --coverage coverage.lcov pytest
```

a `conftest.by` holds fixtures as a `conftest.py` does, and a failure is reported at
the `.by` line. see [`by run`](../cli-reference.md) for what a run in place covers.
`by run --in-build pytest` runs the tests in a staged tree instead, where their node
ids are the transpiled `.py` paths, and `.by` test files can also be run from a build:

```sh
by build
pytest build/
```

## see also

- [pytest documentation](https://docs.pytest.org/)
- framework compatibility matrix in the [frameworks overview](index.md#basedpython-features-and-framework-compatibility)
