# framework support

the type checker knows the types that these frameworks create at runtime, such as
synthesized constructors, model fields and injected fixtures

<div class="grid cards" markdown>

- :simple-pydantic:{ .lg .middle } **[Pydantic](pydantic.md)**

    ______________________________________________________________________

    model fields, synthesized constructors, validators, and generic models

- :simple-sqlalchemy:{ .lg .middle } **[SQLAlchemy](sqlalchemy.md)**

    ______________________________________________________________________

    2.0 declarative models, `Mapped[T]` columns, and mixins

- :simple-pytest:{ .lg .middle } **[pytest](pytest.md)**

    ______________________________________________________________________

    types for injected fixtures and parametrized values, and errors for
    fixtures that don't exist

- :material-drama-masks:{ .lg .middle } **[Playwright](playwright.md)**

    ______________________________________________________________________

    assertions that don't wait, selectors that don't parse, and the locator
    under the cursor

- :material-view-dashboard-outline:{ .lg .middle } **[basedpython-ui](basedpython-ui.md)**

    ______________________________________________________________________

    composition scopes, observable state, and checks for state that would go
    stale

- :simple-django:{ .lg .middle } **[Django](django.md)**

    ______________________________________________________________________

    model fields, reverse accessors, querysets, settings and
    [templates](django-templates.md)

</div>

support for a framework turns on when the framework is installed in the project's
environment. there is nothing to configure. django also needs `django-stubs`, because
django has no type annotations of its own

when a pattern is too dynamic to follow, the checker uses the types the framework
declares. that can give an `Unknown` type or an `missing-attribute` error, which an
annotation usually fixes. each framework's page lists its limitations

## basedpython features and framework compatibility

basedpython features work inside framework classes and functions, with these exceptions:

- `init(...)` and `data class` are errors in a pydantic, sqlalchemy or django model,
    because the framework creates the constructor itself
- an enum with payloads needs extra care as a field type. see the
    [pydantic](pydantic.md#payload-enums-as-field-types) and
    [sqlalchemy](sqlalchemy.md#enum-columns) pages
