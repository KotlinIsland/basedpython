# playwright support

a test that reads the page once passes or fails by how fast the page was. `by check` reports it, and
offers the assertion that waits:

```by
from playwright.sync_api import Page

def test_save(page: Page):
    page.get_by_role("button", name="Save").click()
    assert page.get_by_text("Saved").is_visible()  # error[non-retrying-assertion]
```

```by
from playwright.sync_api import Page, expect

def test_save(page: Page):
    page.get_by_role("button", name="Save").click()
    expect(page.get_by_text("Saved")).to_be_visible()
```

playwright ships its own types, so locators, events and options are checked like those of any other
library. the `page` fixture has a type in tests, like every other [pytest](pytest.md) fixture

## what is reported

| rule                             | reports                                                                      |
| -------------------------------- | ---------------------------------------------------------------------------- |
| `non-retrying-assertion`         | an `assert` of `is_visible()`, `count() == 3`, `page.url == "..."` and so on |
| `uncalled-assertion`             | `expect(locator).to_be_visible` without the `()`, which checks nothing       |
| `invalid-playwright-selector`    | a literal selector that playwright cannot parse, like `button[name=save`     |
| `playwright-sync-api-in-async`   | `sync_playwright()` entered or started in an `async def`                     |
| `conflicting-playwright-plugins` | `pytest-playwright` and `pytest-playwright-asyncio` installed together       |

- `pytest-playwright` and `pytest-playwright-asyncio` can be installed together if pytest is run with
    `-p no:playwright` or `-p no:playwright-asyncio`. in such a project, turn
    `conflicting-playwright-plugins` off
- a selector is checked for its `>>` parts and the css in them. an xpath, the body of any other engine
    and the name of an engine are not checked, because a project can register its own engines

## events as blocks

`page.on` takes a [trailing block](../features/trailing-lambdas.md). `it` is what the event passes:

```by
from playwright.sync_api import Page

def accept_dialogs(page: Page):
    page.on("dialog"):
        it.accept()  # `it` is a `Dialog`
```

## using a browser that is already open

set `BY_PLAYWRIGHT_ENDPOINT` to the address of a playwright server, as `playwright run-server` prints it,
and `by run pytest` runs browser tests in that server's browser:

- it works with `pytest-playwright` and `pytest-playwright-asyncio`
- if the project has its own `connect_options` fixture, that fixture is used instead
- workers of pytest-xdist still launch their own browsers
