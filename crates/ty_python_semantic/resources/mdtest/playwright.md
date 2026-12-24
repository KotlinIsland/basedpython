# Playwright

Playwright ships its own types, so most of its API checks like any other. These are the mistakes its
types let through.

```toml
[environment]
python-version = "3.13"
```

## An `assert` of what a page shows

A page changes after the action that changes it returns, so an `assert` that reads it once passes or
fails by how fast the page was. An assertion of `expect` waits.

`playwright/sync_api.pyi`:

```pyi
class LocatorAssertions:
    def to_be_visible(self) -> None: ...
    def not_to_be_visible(self) -> None: ...

class Locator:
    def count(self) -> int: ...
    def is_visible(self, *, timeout: float | None = None) -> bool: ...
    def text_content(self) -> str | None: ...
    def inner_text(self) -> str: ...
    def get_attribute(self, name: str) -> str | None: ...

class Page:
    @property
    def url(self) -> str: ...
    def title(self) -> str: ...
    def get_by_text(self, text: str) -> Locator: ...

def expect(actual: Locator) -> LocatorAssertions: ...
```

`states.py`:

```py
from playwright.sync_api import Page

def check_saved(page: Page):
    saved = page.get_by_text("Saved")
    assert saved.is_visible()  # snapshot: non-retrying-assertion
```

```snapshot
warning[non-retrying-assertion]: `is_visible` reads the page once, and does not wait for it to change
 --> src/states.py:5:12
  |
5 |     assert saved.is_visible()  # snapshot: non-retrying-assertion
  |            ^^^^^^^^^^^^^^^^^^
help: `expect(...).to_be_visible(...)` waits until it holds
  |
  - from playwright.sync_api import Page
1 + from playwright.sync_api import Page, expect
2 |
3 | def check_saved(page: Page):
4 |     saved = page.get_by_text("Saved")
  -     assert saved.is_visible()  # snapshot: non-retrying-assertion
5 +     expect(saved).to_be_visible()  # snapshot: non-retrying-assertion
  |
note: This is an unsafe fix and may change runtime behavior
```

A negated read has a negated assertion:

`negated.py`:

```py
from playwright.sync_api import Page, expect

def check_saved(page: Page):
    assert not page.get_by_text("Saved").is_visible()  # snapshot: non-retrying-assertion
```

```snapshot
warning[non-retrying-assertion]: `is_visible` reads the page once, and does not wait for it to change
 --> src/negated.py:4:12
  |
4 |     assert not page.get_by_text("Saved").is_visible()  # snapshot: non-retrying-assertion
  |            ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
help: `expect(...).not_to_be_visible(...)` waits until it holds
  |
3 | def check_saved(page: Page):
  -     assert not page.get_by_text("Saved").is_visible()  # snapshot: non-retrying-assertion
4 +     expect(page.get_by_text("Saved")).not_to_be_visible()  # snapshot: non-retrying-assertion
  |
note: This is an unsafe fix and may change runtime behavior
```

A comparison with a value the page shows is reported too, whichever side the value is on:

`values.py`:

```py
from playwright.sync_api import Page

def check_values(page: Page):
    items = page.get_by_text("item")
    assert items.count() == 3  # snapshot: non-retrying-assertion
    assert "total" == items.text_content()  # error: [non-retrying-assertion] "`text_content` reads the page once"
    assert "tot" in items.inner_text()  # error: [non-retrying-assertion]
    assert items.get_attribute("href") != "/"  # error: [non-retrying-assertion]
    assert page.title() == "Home"  # error: [non-retrying-assertion]
    assert page.url == "https://example.com"  # error: [non-retrying-assertion]
```

```snapshot
warning[non-retrying-assertion]: `count` reads the page once, and does not wait for it to change
 --> src/values.py:5:12
  |
5 |     assert items.count() == 3  # snapshot: non-retrying-assertion
  |            ^^^^^^^^^^^^^^^^^^
help: `expect(...).to_have_count(...)` waits until it holds
  |
  - from playwright.sync_api import Page
1 + from playwright.sync_api import Page, expect
2 |
3 | def check_values(page: Page):
4 |     items = page.get_by_text("item")
  -     assert items.count() == 3  # snapshot: non-retrying-assertion
5 +     expect(items).to_have_count(3)  # snapshot: non-retrying-assertion
6 |     assert "total" == items.text_content()  # error: [non-retrying-assertion] "`text_content` reads the page once"
  |
note: This is an unsafe fix and may change runtime behavior
```

Any other use of the value is left alone. No assertion waits for `count() > 3`, and a value read
into a name may be read when the page has settled:

`other.py`:

```py
from playwright.sync_api import Page

def check_values(page: Page):
    items = page.get_by_text("item")
    assert items.count() > 3  # ok
    visible = items.is_visible()
    assert visible  # ok
    assert items.get_attribute("href") == None  # ok, no assertion takes `None`
```

A fix is offered where the assertion says the same. `to_have_count` refuses all but an `int`, and a
comment in the `assert` has no place in the assertion:

`no_fix.py`:

```py
from playwright.sync_api import Page

def check_values(page: Page, expected: object):
    items = page.get_by_text("item")
    assert items.count() == expected  # snapshot: non-retrying-assertion
    assert (
        # the page starts empty
        items.is_visible()  # error: [non-retrying-assertion]
    )
```

```snapshot
warning[non-retrying-assertion]: `count` reads the page once, and does not wait for it to change
 --> src/no_fix.py:5:12
  |
5 |     assert items.count() == expected  # snapshot: non-retrying-assertion
  |            ^^^^^^^^^^^^^^^^^^^^^^^^^
help: `expect(...).to_have_count(...)` waits until it holds
```

## An `assert` in an async test

The read is awaited, and so is the assertion that replaces it.

`playwright/async_api.pyi`:

```pyi
class Locator:
    async def is_visible(self) -> bool: ...

class LocatorAssertions:
    async def to_be_visible(self) -> None: ...

def expect(actual: Locator) -> LocatorAssertions: ...
```

`test_async.py`:

```py
from playwright.async_api import Locator, expect

async def check_saved(saved: Locator):
    assert await saved.is_visible()  # snapshot: non-retrying-assertion
```

```snapshot
warning[non-retrying-assertion]: `is_visible` reads the page once, and does not wait for it to change
 --> src/test_async.py:4:12
  |
4 |     assert await saved.is_visible()  # snapshot: non-retrying-assertion
  |            ^^^^^^^^^^^^^^^^^^^^^^^^
help: `expect(...).to_be_visible(...)` waits until it holds
  |
3 | async def check_saved(saved: Locator):
  -     assert await saved.is_visible()  # snapshot: non-retrying-assertion
4 +     await expect(saved).to_be_visible()  # snapshot: non-retrying-assertion
  |
note: This is an unsafe fix and may change runtime behavior
```

## A class of the same name

Only Playwright's own classes, and subclasses of them, are read this way.

```py
class Locator:
    def is_visible(self) -> bool:
        return True

def check_own(locator: Locator):
    assert locator.is_visible()  # ok
```

## A method a subclass overrides

What the override reads is not known, so only the methods it leaves to Playwright are reported.

`playwright/sync_api.pyi`:

```pyi
class Locator:
    def is_visible(self) -> bool: ...
    def is_hidden(self) -> bool: ...
```

`rows.py`:

```py
from playwright.sync_api import Locator

class Rows(Locator):
    def is_visible(self) -> bool:
        return True

def check_rows(rows: Rows):
    assert rows.is_visible()  # ok
    assert rows.is_hidden()  # error: [non-retrying-assertion]
```

## An assertion that is never called

`playwright/sync_api.pyi`:

```pyi
class LocatorAssertions:
    def to_be_visible(self) -> None: ...

class Locator: ...

def expect(actual: Locator) -> LocatorAssertions: ...
```

`test_uncalled.py`:

```py
from playwright.sync_api import Locator, expect

def check_visible(locator: Locator):
    expect(locator).to_be_visible()  # ok
    expect(locator).to_be_visible  # snapshot: uncalled-assertion
```

```snapshot
error[uncalled-assertion]: `to_be_visible` is never called, so nothing is checked
 --> src/test_uncalled.py:5:5
  |
5 |     expect(locator).to_be_visible  # snapshot: uncalled-assertion
  |     ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^
help: Call it
```

## An invalid selector

`playwright/sync_api.pyi`:

```pyi
class Locator:
    def locator(self, selector_or_locator: "str | Locator", *, has: "Locator | None" = None) -> "Locator": ...

class Page:
    def locator(self, selector: str) -> Locator: ...
    def click(self, selector: str, *, timeout: float | None = None) -> None: ...
```

`test_selectors.py`:

```py
from playwright.sync_api import Page

SAVE = "button:has-text("

def check_selectors(page: Page, selector: str):
    page.locator("button[name=save")  # snapshot: invalid-playwright-selector

    # error: [invalid-playwright-selector] "Invalid selector: a css selector ends where more was expected"
    page.click(selector="a >")
    page.locator("div").locator("a >> >> b")  # error: [invalid-playwright-selector]
    page.locator(SAVE)  # error: [invalid-playwright-selector]

    page.locator("button:has-text('Save') >> nth=0")  # ok
    page.locator("//button[")  # ok, an xpath is not read
    page.locator("mine=button[")  # ok, a project can register an engine of its own
    page.locator("div").locator(page.locator("a"))  # ok
    page.locator(selector)  # ok

    # a locator puts these after its own selector, where they are not the first part
    page.locator('internal:and="a"')  # error: [invalid-playwright-selector]
    page.locator("div").locator('internal:and="a"')  # ok
```

```snapshot
error[invalid-playwright-selector]: Invalid selector: a `[` in a css selector is never closed
 --> src/test_selectors.py:6:18
  |
6 |     page.locator("button[name=save")  # snapshot: invalid-playwright-selector
  |                  ^^^^^^^^^^^^^^^^^^
```

## The sync API in a coroutine

`playwright/sync_api.pyi`:

```pyi
class Playwright: ...

class PlaywrightContextManager:
    def __enter__(self) -> Playwright: ...
    def __exit__(self, *args: object) -> None: ...
    def start(self) -> Playwright: ...

def sync_playwright() -> PlaywrightContextManager: ...
```

`main.py`:

```py
from playwright.sync_api import sync_playwright

async def main():
    with sync_playwright() as playwright:  # snapshot: playwright-sync-api-in-async
        pass

    sync_playwright().start()  # error: [playwright-sync-api-in-async]

    def in_a_thread():
        with sync_playwright():  # ok
            pass

def run():
    with sync_playwright():  # ok
        pass
```

```snapshot
warning[playwright-sync-api-in-async]: The sync API of Playwright refuses to run in an asyncio event loop
 --> src/main.py:4:10
  |
4 |     with sync_playwright() as playwright:  # snapshot: playwright-sync-api-in-async
  |          ^^^^^^^^^^^^^^^^^
help: Use `async_playwright` from `playwright.async_api`
```

## Both pytest plugins

`pytest-playwright` and `pytest-playwright-asyncio` each refuse to run beside the other, unless
pytest is told to leave one out.

```toml
[environment]
python-version = "3.13"
python = "/.venv"
```

`/.venv/<path-to-site-packages>/playwright/sync_api.pyi`:

```pyi
class Page: ...
```

`/.venv/<path-to-site-packages>/pytest_playwright/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_playwright-1.0.0.dist-info/RECORD`:

```text
pytest_playwright/__init__.py,,
```

`/.venv/<path-to-site-packages>/pytest_playwright_asyncio/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/pytest_playwright_asyncio-1.0.0.dist-info/RECORD`:

```text
pytest_playwright_asyncio/__init__.py,,
```

`test_page.py`:

```py
from playwright.sync_api import Page  # snapshot: conflicting-playwright-plugins
```

```snapshot
warning[conflicting-playwright-plugins]: `pytest-playwright` and `pytest-playwright-asyncio` are both installed, and refuse to run together
 --> src/test_page.py:1:6
  |
1 | from playwright.sync_api import Page  # snapshot: conflicting-playwright-plugins
  |      ^^^^^^^^^^^^^^^^^^^
info: pytest does not start unless `-p no:playwright` or `-p no:playwright-asyncio` turns one off
help: Keep the one for the API the tests use
```
