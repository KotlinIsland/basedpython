# sqlalchemy support

sqlalchemy 2.0 declarative models get a typed constructor, built from their `Mapped[T]`
annotations:

```by
from sqlalchemy.orm import DeclarativeBase, Mapped, mapped_column

class Base(DeclarativeBase)

class User(Base):
    __tablename__ = "user"
    id: Mapped[int] = mapped_column(primary_key=True)
    name: Mapped[str]
    email: Mapped[str | None]

user = User(name="Alice", email="alice@example.com")
user.name       # str
User(nam="x")   # error: `name` is not a parameter
User(name=1)    # error: expected `str`
```

there is nothing to set up: sqlalchemy 2.0 ships its own type annotations

## what is supported

- every constructor parameter is a keyword and is optional, because sqlalchemy checks
    required columns when it writes to the database
- `relationship()` fields are constructor keywords too
- fields from abstract models and mixins are included
- a model with its own `def __init__` uses that signature
- `MappedAsDataclass` models are checked as dataclasses
- `select()`, `session.execute()`, `session.scalars()`, `session.query()` and their async
    versions return typed results

relationships:

```by
class User(Base):
    __tablename__ = "user"
    id: Mapped[int] = mapped_column(primary_key=True)
    posts: Mapped[list[Post]] = relationship(back_populates="author")

class Post(Base):
    __tablename__ = "post"
    id: Mapped[int] = mapped_column(primary_key=True)
    author_id: Mapped[int] = mapped_column(ForeignKey("user.id"))
    author: Mapped[User] = relationship(back_populates="posts")

user = User(posts=[])
```

[`?.`](../features/optional-chaining.md) works across a nullable relationship:

```by
def city_of(user: User) -> str | None:
    return user.address?.city
```

## limitations

### `DynamicMapped` and `WriteOnlyMapped`

only `Mapped[T]` fields become constructor parameters. a `DynamicMapped` or
`WriteOnlyMapped` field can be used, but not passed to the constructor

### columns without `Mapped`

a `Column()` attribute without a `Mapped` annotation is not a constructor parameter. use
the `Mapped` syntax of sqlalchemy 2.0

### enum columns

to store a basedpython enum with payloads, write a `TypeDecorator` that converts it, and
annotate the column as `Mapped[YourEnum]`

### unresolved bases

a model with a base class that cannot be resolved keeps sqlalchemy's own constructor,
which accepts any keyword

## errors

the `init(...)` shorthand and `data class` are errors on a declarative model, because
sqlalchemy creates the constructor. `by run`, `by build` and `by transpile` report them, and
`by check` does not:

```by
class User(Base):
    __tablename__ = "user"
    id: Mapped[int] = mapped_column(primary_key=True)

    init(let name: str)  # error
```

declare columns instead, or write a plain `def __init__`

## see also

- [sqlalchemy 2.0 documentation](https://docs.sqlalchemy.org/en/20/)
- [using basedpython features with frameworks](index.md#basedpython-features-and-framework-compatibility)
