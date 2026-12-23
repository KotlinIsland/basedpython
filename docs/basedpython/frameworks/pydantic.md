# pydantic support

pydantic v2 models are type-checked with the constructor and field types they have at
runtime:

```by
from pydantic import BaseModel, Field

class User(BaseModel):
    id: int
    name: str
    email: str | None = None
    age: int = Field(gt=0, default=18)

user = User(id=1, name="Alice")
user.email  # str | None
```

there is nothing to set up: pydantic ships its own type annotations

## what is supported

- fields declared with an annotation, with or without `Field(...)`
- generic models, including explicit type arguments in a constructor call
- `@computed_field`, `@field_validator` and `@model_validator`
- `model_config` and class keywords. settings merge across bases from left to right, and a
    subclass can override an inherited one, such as `frozen=False` over a frozen base

basedpython features such as [`?.`](../features/optional-chaining.md) and
[`cast!`](../features/cast.md#cast-raise-on-a-mismatch) work in models and on their fields. a mutable field
default such as `items: list[int] = []` is copied for each instance by pydantic

a generic model:

```by
from pydantic import BaseModel

class Container[T](BaseModel):
    value: T
    label: str

int_box = Container[int](value=42, label="answer")
str_box = Container[str](value="hello", label="greeting")
```

a computed field:

```by
from pydantic import BaseModel, computed_field

class User(BaseModel):
    first: str
    last: str

    @computed_field
    @property
    def full_name(self) -> str:
        return f"{self.first} {self.last}"
```

## limitations

### payload enums as field types

an [enum](../features/enums.md) without payloads works as a field type. for an enum with
payloads, name the variants. using the enum itself as the field type makes pydantic raise
an error when the model is created:

```by
from pydantic import BaseModel

enum class Shape:
    case Circle(radius: float)
    case Square(side: float)

class Drawing(BaseModel):
    shape: Shape.Circle | Shape.Square
```

### `model_dump()` return type

with pydantic older than 2.14, values from `model_dump()` have no precise type. cast them:

```by
name = item.model_dump()["name"] cast! str
```

## errors

the `init(...)` shorthand is an error in a model, because pydantic creates `__init__` from
the fields:

```by
class User(BaseModel):
    init(let name: str)  # error
```

declare fields instead, and use a validator for custom logic. a plain `def __init__` is
accepted

`data class` is an error on a model too. use a plain `class`

`by run`, `by build` and `by transpile` report both errors. `by check` does not

## see also

- [pydantic documentation](https://docs.pydantic.dev/latest/)
- [using basedpython features with frameworks](index.md#basedpython-features-and-framework-compatibility)
