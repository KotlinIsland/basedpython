# pytest-asyncio

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["pytest==9.0.1", "pytest-asyncio==1.5.0", "anyio==4.16.0"]
```

These tests see the installed packages without their distribution metadata, so the `pytest11` entry
points of pytest-asyncio and anyio are not found. Each configuration loads the plugins it uses by
name instead, with `--disable-plugin-autoload` so that an installation with the entry points does
not load them twice.

## Auto mode awaits every asynchronous fixture

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
addopts = "--disable-plugin-autoload -p pytest_asyncio.plugin"
```

`test_auto.py`:

```py
import pytest
from typing import AsyncIterator

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
async def yielded() -> AsyncIterator[str]:
    yield ""

def test_it(returned, yielded) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(yielded)  # revealed: str
```

## Strict mode awaits only the fixtures pytest-asyncio declares

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
addopts = "--disable-plugin-autoload -p pytest_asyncio.plugin"
```

`test_strict.py`:

```py
import pytest
import pytest_asyncio

@pytest_asyncio.fixture
async def declared() -> int:
    return 1

@pytest_asyncio.fixture(name="renamed")
async def _make_text() -> str:
    return ""

@pytest.fixture
async def plain() -> int:
    return 1

def test_it(declared, renamed, plain) -> None:
    reveal_type(declared)  # revealed: int
    reveal_type(renamed)  # revealed: str
    reveal_type(plain)  # revealed: plain@test_it
```

## A parametrized test keeps the values written in its marks

pytest-asyncio's `pytest_generate_tests` hook reads the `asyncio` mark of each test, but changes
none of its `parametrize` marks, so the values they write reach the test as written: a synchronous
test's, which the hook returns at once for, and a coroutine test's it runs. The hook is read only
for the releases whose behavior is known, which the distribution's `METADATA` names; without it, a
`pytest_generate_tests` hook of an unknown release may change any test's values.

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
addopts = "--disable-plugin-autoload -p pytest_asyncio.plugin"
```

`/.venv/<path-to-site-packages>/pytest_asyncio-1.5.0.dist-info/METADATA`:

```text
Metadata-Version: 2.4
Name: pytest-asyncio
Version: 1.5.0
```

`test_parametrized.py`:

```py
import pytest

@pytest.mark.parametrize("x", [1, 2])
def test_synchronous(x) -> None:
    reveal_type(x)  # revealed: Literal[1, 2]

@pytest.mark.asyncio
@pytest.mark.parametrize("y", ["a"])
async def test_coroutine(y) -> None:
    reveal_type(y)  # revealed: Literal["a"]
```

## anyio's plugin passes what pytest-asyncio awaits

anyio sets up an asynchronous fixture itself when the test's fixtures include `anyio_backend`, and
passes what it awaits from it, so the fixture provides the same value with anyio loaded.

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
addopts = "--disable-plugin-autoload -p pytest_asyncio.plugin -p anyio.pytest_plugin"
```

`test_anyio.py`:

```py
import pytest
from typing import AsyncIterator

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
async def yielded() -> AsyncIterator[str]:
    yield ""

def test_it(returned, yielded) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(yielded)  # revealed: str

def test_with_backend(returned, yielded, anyio_backend) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(yielded)  # revealed: str
```

## anyio's plugin alone passes what it awaits under pytest 9

anyio awaits an asynchronous fixture for a test whose fixtures include `anyio_backend`, and pytest 9
fails any other test that requests one, so the fixture provides what anyio awaits.

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
addopts = "--disable-plugin-autoload -p anyio.pytest_plugin"
```

`test_anyio_alone.py`:

```py
import pytest
from typing import AsyncIterator

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
async def yielded() -> AsyncIterator[str]:
    yield ""

def test_it(returned, yielded, anyio_backend) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(yielded)  # revealed: str
```

## A `pytest_fixture_setup` of a `conftest.py` leaves what a fixture provides

pytest passes the test the value its own `pytest_fixture_setup` caches on the fixture's definition,
with pytest-asyncio's and anyio's hook wrappers around it, and ignores what the hook returns, so a
`conftest.py` that implements the hook too, as a wrapper or not, leaves what each fixture provides
as it was:

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
addopts = "--disable-plugin-autoload -p pytest_asyncio.plugin -p anyio.pytest_plugin"
```

`conftest.py`:

```py
def pytest_fixture_setup(fixturedef, request):
    print(f"setting up {fixturedef.argname}")
```

`test_observed.py`:

```py
import pytest

@pytest.fixture
async def returned() -> int:
    return 1

@pytest.fixture
def synchronous() -> int:
    return 1

def test_it(returned, synchronous) -> None:
    reveal_type(returned)  # revealed: int
    reveal_type(synchronous)  # revealed: int
```

## Without pytest-asyncio loaded nothing is awaited

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
addopts = "--disable-plugin-autoload"
```

`test_unloaded.py`:

```py
import pytest
import pytest_asyncio

@pytest.fixture
async def returned() -> int:
    return 1

@pytest_asyncio.fixture
async def declared() -> int:
    return 1

def test_it(returned, declared) -> None:
    reveal_type(returned)  # revealed: returned@test_it
    reveal_type(declared)  # revealed: declared@test_it
```
