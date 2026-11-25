# pytest-asyncio

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["pytest==9.0.1", "pytest-asyncio==1.5.0"]
```

These tests see the installed packages without their distribution metadata, so pytest-asyncio's
`pytest11` entry point is not found. Each configuration loads the plugin by name instead, with
`--disable-plugin-autoload` so that an installation with the entry point does not load it twice.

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
