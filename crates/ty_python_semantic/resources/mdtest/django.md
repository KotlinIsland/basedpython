# Django (mock stubs)

Hermetic pins for the *mechanisms* of ty's dedicated django support, using minimal hand-written
stubs that mirror the shapes django-stubs relies on: `Field[_ST, _GT]` descriptor generics whose
specialization is left to per-class `_pyi_private_set_type` / `_pyi_private_get_type` markers,
relation fields whose target comes from the `to=` argument, and the `ModelBase` runtime member
synthesis. The `external/django.md` suite checks the same behaviours against the real django-stubs
package.

Each test uses this environment:

## Field descriptor specialization pinning

The constructor call pins `_ST`/`_GT` from the class's marker declarations; `null=True` unions
`None` onto both sides.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    age = models.IntegerField()
    score = models.IntegerField(null=True)

reveal_type(models.IntegerField())  # revealed: IntegerField[int | str, int]
reveal_type(models.IntegerField(null=True))  # revealed: IntegerField[int | str | None, int | None]

author = Author()
reveal_type(author.age)  # revealed: int
reveal_type(author.score)  # revealed: int | None

author.age = "3"

# error: [invalid-assignment]
author.age = None
```

## A field class without marker declarations degrades to no pinning

The base `Field` declares its markers as `Any`; a custom field that does not redeclare them keeps
the unpinned specialization rather than guessing.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class OpaqueField(Field): ...
```

`main.py`:

```py
from django.db.models.fields import OpaqueField
from django.db import models

class Author(models.Model):
    blob = OpaqueField()

reveal_type(Author().blob)  # revealed: Unknown
```

## Relation fields, attnames, and member synthesis

The `to=` model is substituted for the marker's dynamic parts; `ModelBase`'s runtime members — the
auto `id`, the `pk` alias, and `<field>_id` attnames — are synthesized from the field list.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField()

class Book(models.Model):
    author = models.ForeignKey(Author)
    editor = models.ForeignKey(Author, null=True)

book = Book()
reveal_type(book.author)  # revealed: Author
reveal_type(book.editor)  # revealed: Author | None
reveal_type(book.id)  # revealed: int
reveal_type(book.pk)  # revealed: int
reveal_type(book.author_id)  # revealed: int
reveal_type(book.editor_id)  # revealed: int | None

# a string (lazy) target degrades to no pinning
class Chapter(models.Model):
    book = models.ForeignKey("Book")

reveal_type(Chapter().book)  # revealed: Unknown
```

## An explicit primary key replaces the auto `id`

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`main.py`:

```py
from django.db import models

class Sku(models.Model):
    code = models.CharField(primary_key=True)

sku = Sku()
reveal_type(sku.pk)  # revealed: str

# error: [missing-attribute] "Object of type `Sku` has no attribute `id`"
sku.id
```

## Constructor synthesis and abstract field inheritance

The synthesized `__init__` is keyword-only with every parameter optional. Abstract models contribute
fields to concrete subclasses through the ordinary MRO walk, but get no synthesized members
themselves.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`main.py`:

```py
from django.db import models

class Timestamped(models.Model):
    label = models.CharField()

    class Meta:
        abstract = True

class Article(Timestamped):
    title = models.CharField()

# revealed: (self: Article, /, *, label: str | int = ..., title: str | int = ..., id: int | None = ..., pk: int | None = ...) -> None
reveal_type(Article.__init__)

article = Article(title="t")
reveal_type(article.id)  # revealed: int

# the abstract model keeps the stubs' gradual fallbacks, and django gives it no automatic key
reveal_type(Timestamped.__init__)  # revealed: (self: Timestamped, /, *, label: str | int = ..., pk: Unknown | None = ...) -> None

def _(timestamped: Timestamped):
    reveal_type(timestamped.pk)  # revealed: Any

# error: [unknown-argument]
Article(unknown="x")
```

## A stub that leaves a model's abstractness unsaid

A stub that declares the `abstract` of a model's `Meta` with no value, or with `...`, says nothing
of whether the model is abstract, so that is read from the module the stub describes. A model the
runtime module makes abstract has its fields copied into the models inheriting from it, which have
no link to it. Where the stub describes no module that can be read, whether the model is abstract
can't be told, and a link to it may exist.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/accounts-stubs/__init__.pyi`:

```pyi
from typing import ClassVar

from django.db import models

class Described(models.Model):
    class Meta:
        abstract: ClassVar[bool]

class Elided(models.Model):
    class Meta:
        abstract: ClassVar[bool] = ...
```

`/.venv/<path-to-site-packages>/accounts/__init__.py`:

```py
from django.db import models

class Described(models.Model):
    class Meta:
        abstract = True

class Elided(models.Model):
    class Meta:
        abstract = True
```

`/.venv/<path-to-site-packages>/billing-stubs/__init__.pyi`:

```pyi
from typing import ClassVar

from django.db import models

class Unpaired(models.Model):
    class Meta:
        abstract: ClassVar[bool]
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`main.py`:

```py
from accounts import Described, Elided
from billing import Unpaired

class FromDescribed(Described):
    pass

class FromElided(Elided):
    pass

class FromUnpaired(Unpaired):
    pass

# error: [missing-attribute]
FromDescribed().described_ptr_id

# error: [missing-attribute]
FromElided().elided_ptr_id

FromUnpaired().unpaired_ptr_id  # no diagnostic
```

## Missing stubs diagnostic

Django ships no inline type annotations. When it resolves from its untyped runtime package because
the `django-stubs` PEP 561 package is not installed, the import gets a `missing-framework-stubs`
warning naming the install command.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/models/__init__.py`:

```py
class Model: ...
```

`main.py`:

```py
# error: [missing-framework-stubs] "Types for `django` are incomplete without the `django-stubs` package"
from django.db import models

# error: [missing-framework-stubs]
import django.db.models
```

## A first-party module named like the framework

A first-party module that happens to be called `django` is not the framework, and gets no warning:

`django/__init__.py`:

```py
```

`django/db.py`:

```py
value: int = 1
```

`main.py`:

```py
from django.db import value

reveal_type(value)  # revealed: int
```

## Reverse accessors (same module)

Reverse accessors come from the to-one relation fields of models in the same module: the literal
`related_name`, or `<source>_set` (bare `<source>` for one-to-one).

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...

class OneToOneField(ForeignKey[_ST, _GT]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.IntegerField()

class Book(models.Model):
    author = models.ForeignKey(Author)
    editor = models.ForeignKey(Author, related_name="edited")
    proofreader = models.ForeignKey(Author, related_name="+")

class Profile(models.Model):
    author = models.OneToOneField(Author)

author = Author()
reveal_type(author.book_set)  # revealed: RelatedManager[Book]
reveal_type(author.book_set.most_recent())  # revealed: Book
reveal_type(author.edited)  # revealed: RelatedManager[Book]
reveal_type(author.profile)  # revealed: Profile

# error: [missing-attribute]
author.proofreader_set
```

## Reverse accessors across modules

A relation declared in another module adds its reverse accessor too, where django imports that
module as it is set up: the modules of the installed apps the settings module names, and what they
import. A string `to` names its model by its app label, which the app registry gives.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...

class OneToOneField(ForeignKey[_ST, _GT]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["shop", "blog"]
```

`shop/__init__.py`:

```py
```

`shop/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.IntegerField()
```

`blog/__init__.py`:

```py
```

`blog/models.py`:

```py
from django.db import models
from shop.models import Author

class Post(models.Model):
    author = models.ForeignKey(Author, related_name="posts")

class Note(models.Model):
    author = models.ForeignKey("shop.Author", related_name="notes")
```

`shop/probe.py`:

```py
from shop.models import Author

def _(author: Author):
    reveal_type(author.posts)  # revealed: RelatedManager[Post]
    reveal_type(author.notes)  # revealed: RelatedManager[Note]

    # error: [missing-attribute]
    author.nope
```

## Reverse accessors from a module whose models are read through its bindings

A module none of whose class statements makes a model declares no relation, and the checker skips
reading its classes again. It only does so where it can show that: a base bound to anything but a
class statement of the module, such as an alias, a rebinding or a binding a branch makes, may be a
model, and so is a class inheriting one from another module or through a chain of the module's own
classes. A chain that loops back on itself is read once.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...

class OneToOneField(ForeignKey[_ST, _GT]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["shop", "blog"]
```

`shop/__init__.py`:

```py
```

`shop/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.IntegerField()
```

`blog/__init__.py`:

```py
```

`blog/models.py`:

```py
from blog import aliased, chained, conditional, imported, looping, rebound
```

`blog/aliased.py`:

```py
from django.db import models
from shop.models import Author

Base = models.Model

class Aliased(Base):
    author = models.ForeignKey(Author, related_name="aliased")
```

`blog/rebound.py`:

```py
from django.db import models
from shop.models import Author

class Plain: ...

Base = Plain
Base = models.Model

class Rebound(Base):
    author = models.ForeignKey(Author, related_name="rebound")
```

`blog/conditional.py`:

```py
import os

from django.db import models
from shop.models import Author

if os.environ.get("PLAIN") is not None:
    Base = models.Model
else:
    from django.db.models import Model as Base

class Conditional(Base):
    author = models.ForeignKey(Author, related_name="conditional")
```

`blog/looping.py`:

```py
if False:
    class Ping(Pong): ...
    class Pong(Ping): ...
```

`blog/chained.py`:

```py
from django.db import models
from shop.models import Author

class Stamped(models.Model):
    class Meta:
        abstract = True

class Owned(Stamped): ...

class Chained(Owned):
    author = models.ForeignKey(Author, related_name="chained")
```

`blog/bases.py`:

```py
from django.db import models

class Stamped(models.Model):
    class Meta:
        abstract = True
```

`blog/imported.py`:

```py
from blog.bases import Stamped
from django.db import models
from shop.models import Author

class Imported(Stamped):
    author = models.ForeignKey(Author, related_name="imported")
```

`shop/probe.py`:

```py
from shop.models import Author

def _(author: Author):
    reveal_type(author.aliased)  # revealed: RelatedManager[Aliased]
    reveal_type(author.rebound)  # revealed: RelatedManager[Rebound]
    reveal_type(author.conditional)  # revealed: RelatedManager[Conditional]
    reveal_type(author.chained)  # revealed: RelatedManager[Chained]
    reveal_type(author.imported)  # revealed: RelatedManager[Imported]

    # error: [missing-attribute]
    author.nope
```

## Reverse accessors of a relation the url tree declares

django imports the url tree when it serves its first request, not as it is set up, so a relation a
module only the url tree imports declares may not have been registered yet: its accessor is not
reported, but not certain either.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...

class OneToOneField(ForeignKey[_ST, _GT]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["shop"]
ROOT_URLCONF = "urls"
```

`shop/__init__.py`:

```py
```

`shop/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.IntegerField()
```

`urls.py`:

```py
import pins

urlpatterns = []
```

`pins.py`:

```py
from django.db import models
from shop.models import Author

class Pin(models.Model):
    author = models.ForeignKey(Author, related_name="pins")

    class Meta:
        app_label = "shop"
```

`shop/probe.py`:

```py
from shop.models import Author

def _(author: Author):
    reveal_type(author.pins)  # revealed: RelatedManager[Pin]

    # error: [missing-attribute]
    author.nope
```

## A module django imports as it is set up that reads a reverse accessor

What django imports as it is set up, and what the url tree imports, is read through what each
module's code means, so a module that reads a reverse accessor at its top level is read while the
accessors it reads are still being worked out.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...

class OneToOneField(ForeignKey[_ST, _GT]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["shop", "blog"]
ROOT_URLCONF = "urls"
```

`shop/__init__.py`:

```py
```

`shop/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.IntegerField()
```

`blog/__init__.py`:

```py
```

`blog/models.py`:

```py
from django.db import models
from shop.models import Author

class Post(models.Model):
    author = models.ForeignKey(Author, related_name="posts")
```

`urls.py`:

```py
import views

urlpatterns = []
```

`views.py`:

```py
from shop.models import Author

reveal_type(Author().posts)  # revealed: RelatedManager[Post]

if Author().posts.most_recent():
    pass
```

`shop/probe.py`:

```py
from shop.models import Author

def _(author: Author):
    reveal_type(author.posts)  # revealed: RelatedManager[Post]
```

## Reverse accessors where the settings can't be read

Without a settings module whose installed apps can all be read, a module the checker doesn't read
may declare a relation to any model, so a name a model lacks is not reported. The relations the
checker does read still add their accessors.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...

class OneToOneField(ForeignKey[_ST, _GT]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.IntegerField()

class Book(models.Model):
    author = models.ForeignKey(Author)

def _(author: Author):
    reveal_type(author.book_set)  # revealed: RelatedManager[Book]
    reveal_type(author.nope)  # revealed: Unknown
```

## Reverse accessors where not every installed app can be read

The apps an `INSTALLED_APPS` holds before a value that can't be read are installed, and their
relations add accessors, but an app after them may declare a relation to any model.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        *args: Any,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(
        self,
        to: Any,
        *args: Any,
        related_name: str | None = None,
        primary_key: bool = False,
        null: bool = False,
        **kwargs: Any,
    ) -> None: ...

class OneToOneField(ForeignKey[_ST, _GT]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
import os

INSTALLED_APPS = ["shop"]
INSTALLED_APPS += os.environ["EXTRA_APPS"].split(",")
```

`shop/__init__.py`:

```py
```

`shop/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.IntegerField()

class Book(models.Model):
    author = models.ForeignKey(Author)
```

`shop/probe.py`:

```py
from shop.models import Author

def _(author: Author):
    reveal_type(author.book_set)  # revealed: RelatedManager[Book]
    reveal_type(author.nope)  # revealed: Unknown
```

## Reverse accessors without stubs

Without stubs, a field's keywords are read through django's own constructors as they hand them on:
`OneToOneField` takes `related_name` into `**kwargs` and hands it to `ForeignKey`. A field class of
the project's own is read the same way. A manager accessor's class is one django builds as it adds
the accessor, which only the stubs describe, so it is `Unknown`.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/models/__init__.py`:

```py
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey, OneToOneField as OneToOneField
```

`/.venv/<path-to-site-packages>/django/db/models/base.py`:

```py
class Model:
    def __init__(self, *args, **kwargs):
        pass
```

`/.venv/<path-to-site-packages>/django/db/models/fields/__init__.py`:

```py
class Field:
    def __init__(self, verbose_name=None, name=None, primary_key=False, null=False, unique=False):
        self.null = null

class IntegerField(Field):
    pass
```

`/.venv/<path-to-site-packages>/django/db/models/fields/related.py`:

```py
from django.db.models.fields import Field

class RelatedField(Field):
    def __init__(self, related_name=None, related_query_name=None, **kwargs):
        super().__init__(**kwargs)

class ForeignKey(RelatedField):
    def __init__(self, to, on_delete=None, related_name=None, related_query_name=None, parent_link=False, **kwargs):
        super().__init__(related_name=related_name, related_query_name=related_query_name, **kwargs)

class OneToOneField(ForeignKey):
    def __init__(self, to, on_delete=None, **kwargs):
        kwargs["unique"] = True
        super().__init__(to, on_delete, **kwargs)
```

`main.py`:

```py
# error: [missing-framework-stubs]
from django.db import models

class HiddenFK(models.ForeignKey):
    def __init__(self, to, **kwargs):
        kwargs["related_name"] = "+"
        super().__init__(to, **kwargs)

class PassFK(models.ForeignKey):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)

class Author(models.Model):
    name = models.IntegerField()

class Book(models.Model):
    author = models.ForeignKey(Author, related_name="books")

class Profile(models.Model):
    author = models.OneToOneField(Author, related_name="bio")

class Review(models.Model):
    author = PassFK(Author, None, "reviews")

class Note(models.Model):
    author = HiddenFK(Author, related_name="notes")

author = Author()
reveal_type(author.books)  # revealed: Unknown
reveal_type(author.bio)  # revealed: Profile
reveal_type(author.reviews)  # revealed: Unknown

# error: [missing-attribute]
author.profile

# error: [missing-attribute]
author.notes
```

## Model members without stubs

`ModelBase` sets attributes on each class it makes as a model: `_meta` on every model, the
`DoesNotExist`, `MultipleObjectsReturned` and `NotUpdated` exceptions on one it registers, and an
`objects` manager on a registered model that has no manager of its own or of a model it inherits
from. django-stubs declare them on `Model`; without the stubs they are typed by the values
`ModelBase` sets, read from django's source. Each exception is a class `ModelBase` makes from the
bases its source names, so it reads as a subclass of those.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main", "abstract", "managers", "columns"]
```

`/.venv/<path-to-site-packages>/django/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/core/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/core/exceptions.py`:

```py
class ObjectDoesNotExist(Exception):
    pass

class MultipleObjectsReturned(Exception):
    pass

class ObjectNotUpdated(Exception):
    pass
```

`/.venv/<path-to-site-packages>/django/db/__init__.py`:

```py
class DatabaseError(Exception):
    pass
```

`/.venv/<path-to-site-packages>/django/db/models/__init__.py`:

```py
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.fields.related import ForeignKey as ForeignKey
from django.db.models.manager import Manager as Manager
```

`/.venv/<path-to-site-packages>/django/db/models/options.py`:

```py
class Options:
    pass
```

`/.venv/<path-to-site-packages>/django/db/models/manager.py`:

```py
class BaseManager:
    pass

class Manager(BaseManager):
    pass
```

`/.venv/<path-to-site-packages>/django/db/models/base.py`:

```py
from django.core.exceptions import MultipleObjectsReturned, ObjectDoesNotExist, ObjectNotUpdated
from django.db import DatabaseError
from django.db.models.manager import Manager
from django.db.models.options import Options

class ModelBase(type):
    pass

class Model(metaclass=ModelBase):
    def __init__(self, *args, **kwargs):
        pass
```

`/.venv/<path-to-site-packages>/django/db/models/fields/__init__.py`:

```py
class Field:
    def __init__(self, verbose_name=None, name=None, primary_key=False, null=False):
        self.null = null

class IntegerField(Field):
    pass
```

`/.venv/<path-to-site-packages>/django/db/models/fields/related.py`:

```py
from django.db.models.fields import Field

class ForeignKey(Field):
    def __init__(self, to, on_delete=None, **kwargs):
        super().__init__(**kwargs)
```

`main.py`:

```py
# error: [missing-framework-stubs]
from django.db import models

class Author(models.Model):
    name = models.IntegerField()

reveal_type(Author.objects)  # revealed: Manager
reveal_type(Author._meta)  # revealed: Options
reveal_type(Author()._meta)  # revealed: Options
reveal_type(Author.DoesNotExist)  # revealed: type[ObjectDoesNotExist]
reveal_type(Author.MultipleObjectsReturned)  # revealed: type[MultipleObjectsReturned]
reveal_type(Author.NotUpdated)  # revealed: type[ObjectNotUpdated] & type[DatabaseError]
```

An abstract model is made but not registered, so it has `_meta` and nothing else:

`abstract.py`:

```py
# error: [missing-framework-stubs]
from django.db import models

class Named(models.Model):
    class Meta:
        abstract = True

reveal_type(Named._meta)  # revealed: Options

# error: [missing-attribute]
Named.objects

# error: [missing-attribute]
Named.DoesNotExist
```

A model with a manager of its own gets no `objects`, and neither does one inheriting a manager from
an abstract model. A model inheriting from a registered model reads that model's `objects`:

`managers.py`:

```py
# error: [missing-framework-stubs]
from django.db import models

from main import Author

class Publisher(models.Model):
    people = models.Manager()

# error: [missing-attribute]
Publisher.objects

class Managed(models.Model):
    people = models.Manager()

    class Meta:
        abstract = True

class Imprint(Managed):
    pass

# error: [missing-attribute]
Imprint.objects

class Novelist(Author):
    pass

reveal_type(Novelist.objects)  # revealed: Manager
reveal_type(Novelist.DoesNotExist)  # revealed: type[ObjectDoesNotExist]
```

A to-one relation field's column is `<field>_id`, whatever model its `to` names. The value it holds
is typed by the stubs, so without them it is unknown:

`columns.py`:

```py
# error: [missing-framework-stubs]
from django.db import models

from main import Author

class Book(models.Model):
    author = models.ForeignKey(Author)
    editor = models.ForeignKey(Author, null=True, related_name="edited_books")
    # error: [invalid-model-definition] "Field defines a relation with model `library.Series`, whose app `library` isn't installed"
    series = models.ForeignKey("library.Series")

book = Book()
reveal_type(book.author_id)  # revealed: Unknown
reveal_type(book.editor_id)  # revealed: Unknown
reveal_type(book.series_id)  # revealed: Unknown
```

## Lookup / create / field-name validation

The queryset DSL is validated against the field list: unknown fields error, known lookups check
their operand type, and unrecognized lookups/relations are skipped conservatively.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
from django.db.models.manager import Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class Model:
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, primary_key: bool = False, null: bool = False, choices: Any = None, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any
from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar
from django.db.models.query import QuerySet

_T = TypeVar("_T")

class Manager(Generic[_T]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def get(self, *args: object, **kwargs: object) -> _T: ...
    def create(self, **kwargs: object) -> _T: ...
    def order_by(self, *field_names: str) -> QuerySet[_T, _T]: ...
    def distinct(self, *field_names: str) -> QuerySet[_T, _T]: ...
    def values(self, *fields: str, **expressions: object) -> QuerySet[_T, dict[str, object]]: ...
    def values_list(self, *fields: str, flat: bool = False, named: bool = False) -> QuerySet[_T, object]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Generic, TypeVar

_Model = TypeVar("_Model")
_Row = TypeVar("_Row")

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_Model, _Row]: ...
    def get(self, *args: object, **kwargs: object) -> _Model: ...
    def order_by(self, *field_names: str) -> QuerySet[_Model, _Row]: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()
    status = models.CharField(choices=[("a", "A")])

class Book(models.Model):
    author = models.ForeignKey(Author)

# valid
Author.objects.filter(name="x")
Author.objects.filter(age__gt=3)
Author.objects.filter(pk=1)
Author.objects.filter(name=None)
Book.objects.filter(author__name="x")
Author.objects.create(name="x", age=3)
Author.objects.order_by("-age")

author = Author.objects.get(pk=1)
reveal_type(author.get_status_display())  # revealed: str

# values() / values_list() row types refined from the literal fields
reveal_type(Author.objects.values_list("name", "age"))  # revealed: QuerySet[Author, tuple[str, int]]
reveal_type(Author.objects.values_list("age", flat=True))  # revealed: QuerySet[Author, int]
reveal_type(Author.objects.values("name", "age"))  # revealed: QuerySet[Author, dict[str, str | int]]
reveal_type(Book.objects.values_list("author", flat=True))  # revealed: QuerySet[Book, int]

# error: [invalid-field-lookup] "Model `Author` has no field `nam`"
Author.objects.filter(nam="x")

# django's pattern lookups make a string of their value with `str()`
Author.objects.filter(name__startswith=1)  # ok

# error: [invalid-field-lookup] "Value for `age__gt` has type `list[int]`"
Author.objects.filter(age__gt=[1])

# error: [invalid-field-lookup] "Model `Author` has no field `nope`"
Author.objects.create(nope="x")

# error: [invalid-field-lookup] "Model `Author` has no field `bogus`"
Author.objects.order_by("bogus")

# error: [invalid-field-lookup] "Model `Author` has no field `missing` (in lookup `author__missing`)"
Book.objects.filter(author__missing="x")

# `distinct()`'s field names are resolved as `order_by()`'s are
Book.objects.distinct("author__name")  # ok

# error: [invalid-field-lookup] "Model `Author` has no field `nme`"
Book.objects.distinct("author__nme")
```

## Values given through the primary key and a relation's attname

A model's key and the `<field>_id` attname of a to-one relation hold a value that is read as one
type and assigned as another, as a field's is: the key reads an `int`, and is assigned whatever its
field converts when the row is saved.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.expressions import F as F
from django.db.models.fields import AutoField as AutoField, CharField as CharField, Field as Field
from django.db.models.fields.related import ForeignKey as ForeignKey
from django.db.models.manager import Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class Model:
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/expressions.pyi`:

```pyi
class Combinable: ...

class F(Combinable):
    def __init__(self, name: str) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

from django.db.models.expressions import Combinable

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, primary_key: bool = False, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class AutoField(Field[_ST, _GT]):
    _pyi_private_set_type: Combinable | int | str
    _pyi_private_get_type: int

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | Combinable
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.expressions import Combinable
from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any | Combinable
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, primary_key: bool = False, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar
from django.db.models.query import QuerySet

_T = TypeVar("_T")

class Manager(Generic[_T]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def create(self, **kwargs: object) -> _T: ...
    def update(self, **kwargs: object) -> int: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Generic, TypeVar

_Model = TypeVar("_Model")
_Row = TypeVar("_Row")

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_Model, _Row]: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField()

class Book(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Author)
    editor = models.ForeignKey(Author, null=True)

class Isbn(models.Model):
    code = models.CharField(primary_key=True)

class Cover(models.Model):
    book = models.ForeignKey(Book, primary_key=True)
```

The `id` django adds is an `AutoField`. It takes what an `AutoField` the model declared would, under
its own name and as `pk`, in a lookup, in `create()`, in the constructor and when it is assigned.

`automatic_key.py`:

```py
from django.db.models import F
from main import Author, Book

def _(author: Author):
    Author.objects.filter(pk="1", id__gt=F("pk"))  # ok
    Book.objects.filter(author__pk="1", author__id=F("id"))  # ok
    Author.objects.create(id="5", name="x")  # ok
    Author(id=1, pk=F("id"))  # ok
    author.id = "1"  # ok
    author.pk = F("id")  # ok

    reveal_type(author.id)  # revealed: int

    # error: [invalid-field-lookup] "Value for `pk` has type `Author`, but `Author` expects `Combinable | int | str | None`"
    Author.objects.filter(pk=author)
    # error: [invalid-field-lookup] "Value for `id` has type `Literal[b"x"]`, but `Author` expects `Combinable | int | str`"
    Author.objects.create(id=b"x")
    Author(id=b"x")  # error: [invalid-argument-type]
    author.id = b"x"  # error: [invalid-assignment]

# the constructor takes `id` beside `pk`
# revealed: (self: Author, /, *, name: str | Combinable = ..., id: Combinable | int | str | None = ..., pk: Combinable | int | str | None = ...) -> None
reveal_type(Author.__init__)
```

`pk` is the key the model declares, which may take other values than an `AutoField` does. A model
that declares its key has no `id`.

`declared_key.py`:

```py
from django.db.models import F
from main import Isbn

def _(isbn: Isbn):
    Isbn.objects.filter(pk=F("code"))  # ok
    Isbn(pk="x")  # ok
    isbn.pk = F("code")  # ok
    # a lookup on a `CharField` makes a string of any value
    Isbn.objects.filter(pk=1)  # ok

    Isbn(pk=1)  # error: [invalid-argument-type]
    Isbn(id=1)  # error: [unknown-argument]
```

Django's query reads an attname as the relation itself: `author_id` is the field `author` there,
which takes a row of `Author` as well as a key, and which a lookup goes on through. `update()` reads
its keywords the same way. A key that is itself a relation is that relation under the name `pk` too.

`attname_lookups.py`:

```py
from django.db.models import F
from main import Author, Book, Cover

def _(author: Author, book: Book):
    Book.objects.filter(author_id=author)  # ok
    Book.objects.filter(author_id="1", editor_id=F("author_id"))  # ok
    Book.objects.filter(author_id__name="x")  # ok
    Book.objects.update(author_id=author)  # ok

    # error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author_id__nme`)"
    Book.objects.filter(author_id__nme="x")

    Cover.objects.filter(pk=book)  # ok
    Cover.objects.filter(pk__title="x")  # ok

    # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in lookup `pk__titel`)"
    Cover.objects.filter(pk__titel="x")
```

Assigned, an attname holds the key of the row the relation points at, so it takes what that key
takes and no row: in `create()`, in the constructor and as an attribute.

`attname_assignments.py`:

```py
from django.db.models import F
from main import Author, Book

def _(author: Author, book: Book):
    Book.objects.create(title="t", author_id="1")  # ok
    Book(author_id="1", editor_id=None)  # ok
    book.author_id = "1"  # ok
    book.editor_id = F("author_id")  # ok
    book.editor_id = None  # ok

    # error: [invalid-field-lookup] "Value for `author_id` has type `Author`, but `Book` expects `Combinable | int | str`"
    Book.objects.create(title="t", author_id=author)
    Book(author_id=author)  # error: [invalid-argument-type]
    book.author_id = author  # error: [invalid-assignment]
    book.author_id = None  # error: [invalid-assignment]
```

Django keeps what is assigned to the automatic `id` or to an attname in the row, so a read after an
assignment is the value assigned, as it is for any attribute. A value the column's field only
converts when the row is saved, a string for an integer key, is not of the type the column reads as,
and the read keeps that type. `pk` is a property over the key's column, and is not narrowed.

`reads_after_assignment.py`:

```py
from main import Author, Book

def _(author: Author, book: Book):
    reveal_type(book.author_id)  # revealed: int
    reveal_type(book.editor_id)  # revealed: int | None

    book.editor_id = 5
    reveal_type(book.editor_id)  # revealed: Literal[5]
    book.editor_id = author.id
    reveal_type(book.editor_id)  # revealed: int
    book.editor_id = None
    reveal_type(book.editor_id)  # revealed: None

    author.id = 3
    reveal_type(author.id)  # revealed: Literal[3]
    author.id = "3"
    reveal_type(author.id)  # revealed: int

    author.pk = 7
    reveal_type(author.pk)  # revealed: int
```

## Field names in a model's indexes and constraints

Django's system checks require each field name in `Meta.indexes`, `Meta.unique_together` and the
`UniqueConstraint`s of `Meta.constraints` to name a field the model declares, or its attname
(`models.E012`), and refuse a many-to-many field there (`models.E013`). `pk`, a reverse relation and
a `__` path name no field of the model in that sense.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.constraints import UniqueConstraint as UniqueConstraint
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey, ManyToManyField as ManyToManyField
from django.db.models.indexes import Index as Index
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar
from django.db.models.fields import Field, _ST, _GT

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, null: bool = False, **kwargs: Any) -> None: ...

class ManyToManyField(Field[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/indexes.pyi`:

```pyi
from typing import Any, Sequence

class Index:
    def __init__(
        self, *expressions: Any, fields: Sequence[str] = ..., name: str | None = None, include: Sequence[str] | None = None
    ) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/constraints.pyi`:

```pyi
from typing import Any, Sequence

class BaseConstraint:
    def __init__(self, *, name: str) -> None: ...

class UniqueConstraint(BaseConstraint):
    def __init__(
        self, *expressions: Any, fields: Sequence[str] = (), name: str | None = None, include: Sequence[str] | None = None
    ) -> None: ...
```

`main.py`:

```py
from django.db import models

class Tag(models.Model):
    name = models.CharField()

class Post(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Tag)
    tags = models.ManyToManyField(Tag, related_name="tagged_posts")

    class Meta:
        indexes = [
            models.Index(fields=["-title", "author", "author_id", "id"], name="ok"),
            # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `indexes`)"
            models.Index(fields=["-titel"], name="typo"),
            # error: [invalid-field-lookup] "Model `Post` has no field `pk` (in `indexes`)"
            models.Index(fields=["title"], include=["pk"], name="pk"),
            # error: [invalid-field-lookup] "Model `Post` has no field `author__name` (in `indexes`)"
            models.Index(fields=["author__name"], name="path"),
        ]
        unique_together = [
            ("title", "author_id"),
            # error: [invalid-field-lookup] "`unique_together` can't name the many-to-many field `tags` of model `Post`"
            ("title", "tags"),
        ]
        constraints = [
            # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `constraints`)"
            models.UniqueConstraint(fields=["titel"], name="u"),
        ]

# a `unique_together` whose first element is not itself a group is a single group, as django's
# `normalize_together` reads it
class Pair(models.Model):
    first = models.CharField()
    second = models.CharField()

    class Meta:
        # error: [invalid-field-lookup] "Model `Pair` has no field `secnd` (in `unique_together`)"
        unique_together = ("first", "secnd")

# django checks the options of the models it registers, which an abstract model is not, so an
# abstract model's indexes may name a field only the models inheriting it have
class Stamped(models.Model):
    class Meta:
        abstract = True
        indexes = [models.Index(fields=["created"], name="created")]  # ok

# an index class with an `__init__` of its own may give `fields` another meaning
class Covering(models.Index):
    def __init__(self, *, fields: list[str], name: str) -> None: ...

class Note(models.Model):
    body = models.CharField()

    class Meta:
        indexes = [Covering(fields=["nope"], name="covering")]  # ok
```

## Relation paths of `select_related` and `prefetch_related`

`select_related()` follows foreign keys and one-to-one fields, `__` by `__`, and refuses with a
`FieldError` a name of no field, a concrete field, an attname, `pk` or a many-to-many field.
`prefetch_related()` follows attributes of the model's class, and refuses one the model doesn't have
once the queryset fetches a row.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey, ManyToManyField as ManyToManyField
from django.db.models.manager import Manager as Manager
from django.db.models.query import Prefetch as Prefetch, QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar
from django.db.models.fields import Field, _ST, _GT

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class RelatedField(Field[_ST, _GT]): ...

class ForeignKey(RelatedField[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, null: bool = False, **kwargs: Any) -> None: ...

class ManyToManyField(RelatedField[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar
from django.db.models.query import QuerySet

_T = TypeVar("_T")

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T, _T]: ...
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def select_related(self, *fields: str | None) -> QuerySet[_T, _T]: ...
    def prefetch_related(self, *lookups: object) -> QuerySet[_T, _T]: ...

class Manager(BaseManager[_T]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_Model = TypeVar("_Model")
_Row = TypeVar("_Row")

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_Model, _Row]: ...
    def select_related(self, *fields: str | None) -> QuerySet[_Model, _Row]: ...
    def prefetch_related(self, *lookups: object) -> QuerySet[_Model, _Row]: ...

class Prefetch:
    def __init__(self, lookup: str, queryset: Any = None, to_attr: str | None = None) -> None: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField()

class Tag(models.Model):
    name = models.CharField()

class Post(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Author)
    tags = models.ManyToManyField(Tag)

class Comment(models.Model):
    post = models.ForeignKey(Post)

Comment.objects.select_related("post", "post__author", None)  # ok
Post.objects.filter(title="x").select_related("author")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `athor` (in `select_related`)"
Post.objects.select_related("athor")

# error: [invalid-field-lookup] "Model `Author` has no field `nme` (in `select_related` path `post__author__nme`)"
Comment.objects.select_related("post__author__nme")

# error: [invalid-field-lookup] "`tags` of model `Post` is not a foreign key or a one-to-one field (in `select_related`)"
Post.objects.select_related("tags")

# error: [invalid-field-lookup] "`author_id` of model `Post` is not a foreign key or a one-to-one field (in `select_related`)"
Post.objects.select_related("author_id")

Post.objects.prefetch_related("tags", "author", "comment_set", models.Prefetch("tags"))  # ok
Post.objects.prefetch_related("tags__nme")  # ok: only a single attribute is read

# error: [invalid-field-lookup] "Model `Post` has no attribute `tgs` (in `prefetch_related`)"
Post.objects.prefetch_related("tgs")

# error: [invalid-field-lookup] "Model `Post` has no attribute `comment` (in `prefetch_related`)"
Post.objects.prefetch_related(models.Prefetch("comment"))

# django skips a lookup it has already recorded as done, and a queryset may carry lookups an
# earlier call added, so a name an earlier `to_attr` stores, and any lookup on a queryset rather
# than on a manager, is left alone
Post.objects.prefetch_related(models.Prefetch("tags", to_attr="tag_list"), "tag_list")  # ok
Post.objects.filter(title="x").prefetch_related("tgs")  # ok
```

## `update()` keywords

`update()` reads each keyword with `Options.get_field` and refuses a field that isn't concrete, so a
name of no field, `pk`, a many-to-many field and a reverse relation are errors when it runs. a value
is checked against the field as a `create()` keyword's is.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey, ManyToManyField as ManyToManyField
from django.db.models.manager import Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar
from django.db.models.fields import Field, _ST, _GT

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class RelatedField(Field[_ST, _GT]): ...

class ForeignKey(RelatedField[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, null: bool = False, **kwargs: Any) -> None: ...

class ManyToManyField(RelatedField[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar
from django.db.models.query import QuerySet

_T = TypeVar("_T")

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T, _T]: ...
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def update(self, **kwargs: object) -> int: ...

class Manager(BaseManager[_T]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_Model = TypeVar("_Model")
_Row = TypeVar("_Row")

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_Model, _Row]: ...
    def update(self, **kwargs: object) -> int: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField()

class Tag(models.Model):
    name = models.CharField()

class Post(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Author)
    tags = models.ManyToManyField(Tag)

class Comment(models.Model):
    post = models.ForeignKey(Post)

Post.objects.update(title="x", author=Author(), author_id=1, id=2)  # ok
Post.objects.filter(title="x").update(title="y")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
Post.objects.update(titel="x")

# error: [invalid-field-lookup] "Model `Post` has no field `pk`"
Post.objects.update(pk=1)

# error: [invalid-field-lookup] "`tags` of model `Post` is not a concrete field, which `update` can't set"
Post.objects.update(tags=None)

# error: [invalid-field-lookup] "`comment` of model `Post` is not a concrete field, which `update` can't set"
Post.objects.update(comment=None)

# error: [invalid-field-lookup] "Value for `title` has type `list[Unknown]`, but `Post` expects `str | int`"
Post.objects.update(title=[])
```

## Field names given to `bulk_update()`, `save()` and `refresh_from_db()`

`bulk_update(objs, fields)` and `save(update_fields=...)` take names of concrete fields, read as
`update()` reads its keywords. `refresh_from_db(fields=...)` drops a name of a prefetched relation,
refuses a `__` path, and hands the rest to `only()`, so a name of nothing the model has is refused.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey, ManyToManyField as ManyToManyField
from django.db.models.manager import Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
    def save(self, *, update_fields: Any = None) -> None: ...
    def refresh_from_db(self, using: str | None = None, fields: Any = None) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar
from django.db.models.fields import Field, _ST, _GT

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class RelatedField(Field[_ST, _GT]): ...

class ForeignKey(RelatedField[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, null: bool = False, **kwargs: Any) -> None: ...

class ManyToManyField(RelatedField[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar
from django.db.models.query import QuerySet

_T = TypeVar("_T")

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T, _T]: ...
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def bulk_update(self, objs: object, fields: object, batch_size: int | None = None) -> int: ...

class Manager(BaseManager[_T]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_Model = TypeVar("_Model")
_Row = TypeVar("_Row")

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_Model, _Row]: ...
    def bulk_update(self, objs: object, fields: object, batch_size: int | None = None) -> int: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField()

class Tag(models.Model):
    name = models.CharField()

class Post(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Author)
    tags = models.ManyToManyField(Tag)

class Comment(models.Model):
    post = models.ForeignKey(Post)

post = Post()
Post.objects.bulk_update([post], ["title", "author", "author_id"])  # ok
post.save(update_fields={"title", "author_id"})  # ok
post.refresh_from_db(fields=["title", "pk", "tags", "comment", "comment_set"])  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `bulk_update`)"
Post.objects.bulk_update([post], fields=["titel"])

# error: [invalid-field-lookup] "`tags` of model `Post` is not a concrete field, which `save` can't set"
post.save(update_fields=["title", "tags"])

# error: [invalid-field-lookup] "Model `Post` has no field `pk` (in `save`)"
post.save(update_fields=["pk"])

# error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `refresh_from_db`)"
post.refresh_from_db(None, ["titel"])

# error: [invalid-field-lookup] "`refresh_from_db` takes field names, not the path `author__name`"
post.refresh_from_db(fields=["author__name"])

# a model's own `save` may read its arguments otherwise
class Stamped(models.Model):
    title = models.CharField()

    def save(self, *, update_fields: list[str] | None = None) -> None: ...

Stamped().save(update_fields=["modified"])  # ok
```

## The field names of a `ModelAdmin`'s options

django's admin checks resolve the names in a `ModelAdmin`'s options against the model the admin is
registered for: `@admin.register(Post)` on the class, or `admin.site.register(Post, PostAdmin)`.
`list_display` and `readonly_fields` may also name an attribute of the model or of the admin, and
`list_filter`, `date_hierarchy` and `search_fields` take a path through relations. an admin no
registration in its own module names is left unchecked.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.admin", "main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any
from django.db.models.fields import Field, _ST, _GT

class RelatedField(Field[_ST, _GT]): ...

class ForeignKey(RelatedField[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/apps/__init__.pyi`:

```pyi
from django.apps.config import AppConfig as AppConfig
```

`/.venv/<path-to-site-packages>/django-stubs/apps/config.pyi`:

```pyi
class AppConfig:
    name: str
```

the admin app's config and its site are read from django's source:

`/.venv/<path-to-site-packages>/django/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/contrib/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/contrib/admin/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/contrib/admin/apps.py`:

```py
from django.apps import AppConfig

class SimpleAdminConfig(AppConfig):
    name = "django.contrib.admin"
    default_site = "django.contrib.admin.sites.AdminSite"

class AdminConfig(SimpleAdminConfig):
    default = True
```

`/.venv/<path-to-site-packages>/django/contrib/admin/sites.py`:

```py
class AdminSite:
    def register(self, model_or_iterable, admin_class=None, **options):
        pass

site = AdminSite()
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/__init__.pyi`:

```pyi
from django.contrib.admin.decorators import register as register
from django.contrib.admin.options import ModelAdmin as ModelAdmin
from django.contrib.admin.sites import AdminSite as AdminSite, site as site
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/apps.pyi`:

```pyi
from django.apps import AppConfig

class SimpleAdminConfig(AppConfig):
    default_site: str

class AdminConfig(SimpleAdminConfig): ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/decorators.pyi`:

```pyi
from typing import Any, Callable

def register(*models: Any, site: Any = None) -> Callable[[Any], Any]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/options.pyi`:

```pyi
from typing import Any

class ModelAdmin:
    checks_class: Any
    list_display: Any
    list_filter: Any
    search_fields: Any
    readonly_fields: Any
    ordering: Any
    def check(self, **kwargs: Any) -> list[Any]: ...
    def get_search_fields(self, request: Any) -> Any: ...
    def get_search_results(self, request: Any, queryset: Any, search_term: str) -> Any: ...
    def get_list_select_related(self, request: Any) -> Any: ...
    def get_changelist(self, request: Any, **kwargs: Any) -> Any: ...
    def delete_view(self, request: Any, object_id: str) -> Any: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/sites.pyi`:

```pyi
from typing import Any

class AdminSite:
    def __init__(self, name: str = "admin") -> None: ...
    def register(self, model_or_iterable: Any, admin_class: Any = None, **options: Any) -> None: ...

site: AdminSite
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField()

class Post(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Author)

    def shout(self) -> str:
        return self.title.upper()
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Post

@admin.register(Post)
class PostAdmin(admin.ModelAdmin):
    list_display = ["title", "author", "author__name", "shout", "upper", "delete_view", str]  # ok
    list_filter = ["title", "author__name", ("author", object)]  # ok
    search_fields = ["^title", "=author__name"]  # ok
    readonly_fields = ["title", "shout", "upper"]  # ok
    ordering = ["-title", "pk", "?", "author__nme"]  # ok
    list_select_related = ["author"]  # ok

    def upper(self, obj: Post) -> str:
        return obj.title.upper()

@admin.register(Post)
class TypoAdmin(admin.ModelAdmin):
    # error: [invalid-field-lookup] "`titel` is not a field of model `Post`, nor an attribute of it or of admin `TypoAdmin` (in `list_display`)"
    list_display = ["title", "titel"]
    # error: [invalid-field-lookup] "Model `Author` has no field `nme` (in `list_filter`)"
    list_filter = ["author__nme"]
    # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `search_fields`)"
    search_fields = ["^titel"]
    # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `ordering`)"
    ordering = ["-titel"]
    # error: [invalid-field-lookup] "Model `Post` has no field `athor` (in `raw_id_fields`)"
    raw_id_fields = ["athor"]
    # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `prepopulated_fields`)"
    prepopulated_fields = {"title": ("titel",)}
    # error: [invalid-field-lookup] "`title` of model `Post` is not a foreign key or a one-to-one field (in `list_select_related`)"
    list_select_related = ["title"]

class SiteAdmin(admin.ModelAdmin):
    # error: [invalid-field-lookup] "Model `Post` has no field `creatd` (in `date_hierarchy`)"
    date_hierarchy = "creatd"

admin.site.register(Post, SiteAdmin)

custom = admin.AdminSite()

class CustomSiteAdmin(admin.ModelAdmin):
    # error: [invalid-field-lookup] "Model `Post` has no field `athor` (in `autocomplete_fields`)"
    autocomplete_fields = ["athor"]

custom.register(Post, CustomSiteAdmin)

# no registration in this module names it
class UnregisteredAdmin(admin.ModelAdmin):
    list_display = ["titel"]  # ok

# a registration that may not run
if input():
    class MaybeAdmin(admin.ModelAdmin):
        list_display = ["titel"]  # ok

    admin.site.register(Post, MaybeAdmin)

# an admin that sets attributes as it is made may have any
@admin.register(Post)
class InitAdmin(admin.ModelAdmin):
    list_display = ["computed"]  # ok

    def __init__(self, *args: object) -> None:
        self.computed = 1

# an admin searching its own way may read `search_fields` otherwise
@admin.register(Post)
class OwnSearchAdmin(admin.ModelAdmin):
    search_fields = ["titel"]  # ok

    def get_search_results(self, request: object, queryset: object, search_term: str) -> object:
        return queryset
```

## A `ModelAdmin` of a project that doesn't install the admin

the admin's checks are registered by its app config, so where the project doesn't install the admin
app, no registration has its admin checked.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import CharField as CharField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any

class CharField:
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> str: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/__init__.pyi`:

```pyi
from django.contrib.admin.options import ModelAdmin as ModelAdmin
from django.contrib.admin.sites import AdminSite as AdminSite
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/options.pyi`:

```pyi
from typing import Any

class ModelAdmin:
    checks_class: Any
    def check(self, **kwargs: Any) -> list[Any]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/admin/sites.pyi`:

```pyi
from typing import Any

class AdminSite:
    def register(self, model_or_iterable: Any, admin_class: Any = None, **options: Any) -> None: ...
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Post(models.Model):
    title = models.CharField()
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Post

custom = admin.AdminSite()

class PostAdmin(admin.ModelAdmin):
    list_display = ["titel"]  # ok

custom.register(Post, PostAdmin)
```

## Managers made from a queryset

`BaseManager.from_queryset(SomeQuerySet)` makes a new manager class at runtime, a subclass of the
manager it is called on, and `SomeQuerySet.as_manager()` returns an instance of
`Manager.from_queryset(SomeQuerySet)`. The class made has a method for each method of the queryset
class that the manager lacks, and every method that reaches the queryset calls it on
`get_queryset()`, which returns an instance of the queryset class. The stubs declare these calls as
returning the plain manager, which ty reads as the class django makes instead.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.manager import BaseManager as BaseManager, Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Any, Generic, TypeVar
from typing_extensions import Self

from django.db.models.query import QuerySet

_T = TypeVar("_T", covariant=True)

class BaseManager(Generic[_T]):
    model: type[_T]
    @classmethod
    def from_queryset(cls, queryset_class: type[QuerySet[_T, Any]], class_name: str | None = None) -> type[Self]: ...
    def get_queryset(self) -> QuerySet[_T, _T]: ...
    def all(self) -> QuerySet[_T, _T]: ...

class Manager(BaseManager[_T]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def get(self, *args: object, **kwargs: object) -> _T: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Any, Generic
from typing_extensions import Self, TypeVar

from django.db.models.manager import Manager

_Model = TypeVar("_Model", covariant=True)
_Row = TypeVar("_Row", covariant=True, default=_Model)

class QuerySet(Generic[_Model, _Row]):
    @classmethod
    def as_manager(cls) -> Manager[_Model]: ...
    def filter(self, *args: object, **kwargs: object) -> Self: ...
    def get(self, *args: object, **kwargs: object) -> _Row: ...
    def delete(self) -> int: ...
    def _update(self, values: Any) -> int: ...
```

Whether a method of the queryset reaches the manager is up to django's own `queryset_only` markers,
which no stub can carry, so they are read from django's source:

`/.venv/<path-to-site-packages>/django/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/models/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/models/query.py`:

```py
class QuerySet:
    @classmethod
    def as_manager(cls): ...
    def filter(self, *args, **kwargs): ...
    def get(self, *args, **kwargs): ...
    def delete(self): ...

    delete.queryset_only = True

    def _update(self, values): ...

    _update.queryset_only = False
```

The models, with a queryset class each and the managers made from them:

`main.py`:

```py
from django.db import models

class ItemQuerySet(models.QuerySet["Item", "Item"]):
    def cheap(self) -> "ItemQuerySet":
        return self.filter(price__lt=10)

    def _hidden(self) -> int:
        return 1

    @staticmethod
    def helper() -> int:
        return 2

class Item(models.Model):
    price = models.IntegerField()

    objects = ItemQuerySet.as_manager()

class CustomManager(models.Manager["Thing"]):
    def cheap(self) -> int:
        return 1

class ThingQuerySet(models.QuerySet["Thing", "Thing"]):
    def cheap(self) -> "ThingQuerySet":
        return self

    def fresh(self) -> "ThingQuerySet":
        return self

ThingManager = CustomManager.from_queryset(ThingQuerySet)
Renamed = models.Manager.from_queryset(ThingQuerySet, class_name="Renamed")

class SubclassedManager(models.Manager.from_queryset(ThingQuerySet)):
    def own(self) -> int:
        return 1

class Thing(models.Model):
    objects = ThingManager()
    subclassed = SubclassedManager()
```

`Item.objects` is not the `objects` manager `Model` declares for a model without one of its own:
django's `ModelBase` hands the model's own manager to its `contribute_to_class`, so the binding is
not checked against that declaration, and reading it gives the manager itself.

A manager `as_manager()` returns has the queryset's methods, and the manager's own `filter()`
returns the queryset class too, since it is the queryset's `filter()` that runs:

`as_manager.py`:

```py
from main import Item

reveal_type(Item.objects)  # revealed: ManagerFromItemQuerySet[Item]
reveal_type(Item.objects.cheap())  # revealed: ItemQuerySet
reveal_type(Item.objects.filter(price=1))  # revealed: ItemQuerySet
reveal_type(Item.objects.filter(price=1).cheap())  # revealed: ItemQuerySet
reveal_type(Item.objects.all())  # revealed: ItemQuerySet
reveal_type(Item.objects.get_queryset())  # revealed: ItemQuerySet
reveal_type(Item.objects.get(pk=1))  # revealed: Item
reveal_type(Item.objects.helper())  # revealed: int
```

A private method reaches the manager only where it is marked `queryset_only = False`, and a method
marked `queryset_only = True` never does:

`markers.py`:

```py
from main import Item

reveal_type(Item.objects._update({}))  # revealed: int

# error: [missing-attribute] "Object of type `ManagerFromItemQuerySet[Item]` has no attribute `_hidden`"
Item.objects._hidden()

# error: [missing-attribute] "Object of type `ManagerFromItemQuerySet[Item]` has no attribute `delete`"
Item.objects.delete()
```

Completions on the manager offer the methods it has:

`completions.py`:

```py
from ty_extensions import static_assert
from ty_extensions._internal import has_member
from main import Item

static_assert(has_member(Item.objects, "cheap"))
static_assert(has_member(Item.objects, "_update"))
static_assert(has_member(Item.objects, "get_queryset"))
static_assert(not has_member(Item.objects, "_hidden"))
static_assert(not has_member(Item.objects, "delete"))
```

The lookups of each call are checked against the model's fields:

`lookups.py`:

```py
from main import Item

# error: [invalid-field-lookup] "Model `Item` has no field `nme`"
Item.objects.filter(nme=1)

# error: [invalid-field-lookup] "Model `Item` has no field `nme`"
Item.objects.cheap().filter(nme=1)
```

`from_queryset()` keeps the methods of the manager it is called on, and names the class it makes
after `class_name` where it is given one:

`from_queryset.py`:

```py
from main import Renamed, SubclassedManager, Thing, ThingManager

reveal_type(ThingManager)  # revealed: <class 'CustomManagerFromThingQuerySet'>
reveal_type(Renamed)  # revealed: <class 'Renamed'>
reveal_type(Thing.objects.cheap())  # revealed: int
reveal_type(Thing.objects.fresh())  # revealed: ThingQuerySet
reveal_type(Thing.subclassed.fresh())  # revealed: ThingQuerySet
reveal_type(Thing.subclassed.own())  # revealed: int
```

Where the queryset class can't be told, the stubs' types stand:

`untold.py`:

```py
from django.db import models
from main import ItemQuerySet

def make_queryset() -> type[ItemQuerySet]:
    return ItemQuerySet

reveal_type(models.Manager.from_queryset(make_queryset()))  # revealed: type[Manager[Unknown]]
```

The class `from_queryset()` makes is generic over the model, as the manager class it derives from
is, and a manager read through a model is of that model:

`model.py`:

```py
from main import Item, Thing

reveal_type(Thing.objects)  # revealed: CustomManagerFromThingQuerySet
reveal_type(Thing.subclassed)  # revealed: SubclassedManager[Thing]
reveal_type(Thing.subclassed.model)  # revealed: type[Thing]
reveal_type(Item.objects.model)  # revealed: type[Item]
```

A queryset class that doesn't name its model is generic over it, so a manager made from it is a
manager of the model it is read through, and so are the querysets it hands out:

`plain.py`:

```py
from django.db import models

class PlainQuerySet(models.QuerySet):
    def wide(self):
        return self.filter(width__gt=1)

class Shelf(models.Model):
    width = models.IntegerField()

    objects = PlainQuerySet.as_manager()
    made = models.Manager.from_queryset(PlainQuerySet)()

reveal_type(Shelf.objects)  # revealed: ManagerFromPlainQuerySet[Shelf]
reveal_type(Shelf.objects.wide())  # revealed: PlainQuerySet[Shelf, Shelf]
reveal_type(Shelf.objects.filter(width=1))  # revealed: PlainQuerySet[Shelf, Shelf]
reveal_type(Shelf.objects.get(pk=1))  # revealed: Shelf
reveal_type(Shelf.made)  # revealed: ManagerFromPlainQuerySet[Shelf]
reveal_type(Shelf.made.get(pk=1))  # revealed: Shelf

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.objects.filter(nme=1)

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.objects.wide().filter(nme=1)

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.made.filter(nme=1)
```

A specialization of the class made relates to its bases as a specialization of a class statement
does, so narrowing to a base keeps it as it is, and narrowing it away leaves nothing:

`plain_narrowing.py`:

```py
from typing import Any

from django.db import models
from django.db.models.manager import BaseManager
from ty_extensions import Top, static_assert
from ty_extensions._internal import TypeOf, is_disjoint_from, is_subtype_of
from plain import Shelf

objects = Shelf.objects

if isinstance(objects, models.Manager):
    reveal_type(objects)  # revealed: ManagerFromPlainQuerySet[Shelf]
else:
    reveal_type(objects)  # revealed: Never

if isinstance(objects, BaseManager):
    reveal_type(objects)  # revealed: ManagerFromPlainQuerySet[Shelf]

match objects:
    case models.Manager():
        reveal_type(objects)  # revealed: ManagerFromPlainQuerySet[Shelf]
    case _:
        reveal_type(objects)  # revealed: Never

made = type(objects)
reveal_type(made)  # revealed: type[ManagerFromPlainQuerySet[Shelf]]

if issubclass(made, models.Manager):
    reveal_type(made)  # revealed: type[ManagerFromPlainQuerySet[Shelf]]
else:
    reveal_type(made)  # revealed: Never

static_assert(is_subtype_of(TypeOf[objects], models.Manager[Shelf]))
static_assert(is_subtype_of(TypeOf[objects], Top[models.Manager[Any]]))
static_assert(is_subtype_of(TypeOf[made], type[models.Manager[Shelf]]))
static_assert(not is_disjoint_from(TypeOf[objects], models.Manager[Shelf]))
```

A manager class deriving from the class `from_queryset()` makes, without type arguments, is generic
over the model too:

`plain_subclass.py`:

```py
from django.db import models
from plain import PlainQuerySet

class PlainManager(models.Manager.from_queryset(PlainQuerySet)):
    pass

class Rack(models.Model):
    height = models.IntegerField()

    objects = PlainManager()

reveal_type(Rack.objects)  # revealed: PlainManager[Rack]
reveal_type(Rack.objects.wide())  # revealed: PlainQuerySet[Rack, Rack]

# error: [invalid-field-lookup] "Model `Rack` has no field `nme`"
Rack.objects.filter(nme=1)
```

## The model of a manager

django's `ModelBase` hands a manager a model's body binds to its `contribute_to_class`, and reading
it through the model gives a copy whose `model` is the model it is read through, a model inheriting
the manager included. `get_queryset()` makes the manager's querysets of that model. So where the
manager's class is generic over its model, a manager read through a model is of that model:

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.manager import BaseManager as BaseManager, Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar

from django.db.models.query import QuerySet

_T = TypeVar("_T", covariant=True)

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T, _T]: ...

class Manager(BaseManager[_T]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def get(self, *args: object, **kwargs: object) -> _T: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Generic, TypeVar
from typing_extensions import Self

_Model = TypeVar("_Model", covariant=True)
_Row = TypeVar("_Row", covariant=True)

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> Self: ...
    def get(self, *args: object, **kwargs: object) -> _Row: ...
```

`main.py`:

```py
from typing import TypeVar

from django.db import models

M = TypeVar("M", bound=models.Model)

class ShelfManager(models.Manager[M]):
    def stocked(self) -> int:
        return 1

class Shelf(models.Model):
    width = models.IntegerField()

    stock = models.Manager()
    custom = ShelfManager()
```

`models.Manager()` names no model, but read through `Shelf` it is a manager of `Shelf`, and so is an
instance of a manager class generic over its model:

`plain.py`:

```py
from main import Shelf

reveal_type(Shelf.stock)  # revealed: Manager[Shelf]
reveal_type(Shelf.stock.filter(width=1))  # revealed: QuerySet[Shelf, Shelf]
reveal_type(Shelf.stock.get(pk=1))  # revealed: Shelf
reveal_type(Shelf.custom)  # revealed: ShelfManager[Shelf]
reveal_type(Shelf.custom.get(pk=1))  # revealed: Shelf

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.stock.filter(nme=1)

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.custom.filter(nme=1)
```

The class the manager is read through can be any subclass of the one `type[...]` names:

`subclass_of.py`:

```py
from main import Shelf

def count(model: type[Shelf]) -> None:
    reveal_type(model.stock)  # revealed: Manager[Shelf]
```

A model inheriting a manager, from an abstract model or from a model django registers, reads it as a
manager of its own, and a manager written with a model is read through a model inheriting it as of
that model:

`inherited.py`:

```py
from django.db import models

class Stocked(models.Model):
    count = models.IntegerField()

    stock = models.Manager()

    class Meta:
        abstract = True

class Bin(Stocked):
    pass

class Rack(models.Model):
    height = models.IntegerField()

    stock = models.Manager()
    written = models.Manager["Rack"]()

class TallRack(Rack):
    pass

reveal_type(Bin.stock)  # revealed: Manager[Bin]
reveal_type(Rack.written)  # revealed: Manager[Rack]
reveal_type(TallRack.stock)  # revealed: Manager[TallRack]
reveal_type(TallRack.written)  # revealed: Manager[TallRack]

# error: [invalid-field-lookup] "Model `Bin` has no field `nme`"
Bin.stock.filter(nme=1)
```

A manager written with a model the class it is read through isn't keeps the model it was written
with:

`other_model.py`:

```py
from django.db import models
from main import Shelf

class Crate(models.Model):
    shelf_manager = models.Manager["Shelf"]()

reveal_type(Crate.shelf_manager)  # revealed: Manager[Shelf]
```

## A queryset or manager class that doesn't name its model

django-stubs' mypy plugin reads a queryset or manager class whose header writes its queryset or
manager base without type arguments as generic over that base's type parameters, so
`class PlainManager(models.Manager)` is read as `class PlainManager(models.Manager[_T])`. Read
through a model, such a manager is of that model:

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.manager import BaseManager as BaseManager, Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar

from django.db.models.base import Model
from django.db.models.query import QuerySet

_T = TypeVar("_T", bound=Model, covariant=True)

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T]: ...

class Manager(BaseManager[_T]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T]: ...
    def get(self, *args: object, **kwargs: object) -> _T: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Generic
from typing_extensions import Self, TypeVar

from django.db.models.base import Model

_Model = TypeVar("_Model", bound=Model, covariant=True)
_Row = TypeVar("_Row", covariant=True, default=_Model)

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> Self: ...
    def get(self, *args: object, **kwargs: object) -> _Row: ...
```

`main.py`:

```py
from django.db import models

class PlainManager(models.Manager):
    def stocked(self) -> int:
        return 1

class SubPlainManager(PlainManager):
    pass

class Shelf(models.Model):
    width = models.IntegerField()

    plain = PlainManager()
    sub_plain = SubPlainManager()
```

The base is not missing its type argument: the class is generic over it, as it would be written
`models.Manager[_T]`. A class deriving from such a class without type arguments is generic over the
model too:

`read.py`:

```py
from main import PlainManager, Shelf, SubPlainManager

reveal_type(PlainManager)  # revealed: <class 'PlainManager'>
reveal_type(Shelf.plain)  # revealed: PlainManager[Shelf]
reveal_type(Shelf.plain.filter())  # revealed: QuerySet[Shelf, Shelf]
reveal_type(Shelf.plain.get(pk=1))  # revealed: Shelf
reveal_type(Shelf.sub_plain)  # revealed: SubPlainManager[Shelf]
reveal_type(Shelf.sub_plain.get(pk=1))  # revealed: Shelf

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.plain.filter(nme=1)

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.sub_plain.filter(nme=1)
```

A queryset class is generic over the model and the row type, and the row type defaults to the model.
Inside the class, a queryset may be of any model, so its lookups aren't checked:

`queryset.py`:

```py
from django.db import models
from main import Shelf

class PlainQuerySet(models.QuerySet):
    def wide(self):
        return self.filter(width__gt=1)  # ok

def wide_shelves(shelves: PlainQuerySet[Shelf]) -> None:
    reveal_type(shelves.wide())  # revealed: PlainQuerySet[Shelf, Shelf]
    reveal_type(shelves.get(pk=1))  # revealed: Shelf

    # error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
    shelves.filter(nme=1)

# error: [missing-type-argument] "Missing type argument for generic class `PlainQuerySet` (expected 1 type argument)"
def any_shelves(shelves: PlainQuerySet) -> None: ...
```

A class that is generic otherwise, through a type parameter of its own or through another base, is
left as written:

`generic_otherwise.py`:

```py
from typing import Generic, TypeVar

from django.db import models

M = TypeVar("M", bound=models.Model)
X = TypeVar("X")

class Tagged(Generic[X]): ...

# error: [missing-type-argument]
class TaggedQuerySet(Tagged[X], models.QuerySet): ...
class OwnQuerySet(models.QuerySet[M], Generic[M]): ...

reveal_type(OwnQuerySet[models.Model]().filter())  # revealed: OwnQuerySet[Model]
```

## Lookups through a queryset whose model is a type variable

A lookup through a queryset or manager whose model is a type variable is checked as an attribute of
a value of that variable is: against the model the variable is bound to, and against each model a
constrained variable stands for, reported for the first it fails for:

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField
from django.db.models.manager import BaseManager as BaseManager, Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar

from django.db.models.base import Model
from django.db.models.query import QuerySet

_T = TypeVar("_T", bound=Model, covariant=True)

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T]: ...

class Manager(BaseManager[_T]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T]: ...
    def get(self, *args: object, **kwargs: object) -> _T: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Generic
from typing_extensions import Self, TypeVar

from django.db.models.base import Model

_Model = TypeVar("_Model", bound=Model, covariant=True)
_Row = TypeVar("_Row", covariant=True, default=_Model)

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> Self: ...
    def get(self, *args: object, **kwargs: object) -> _Row: ...
```

`main.py`:

```py
from django.db import models

class Shelf(models.Model):
    width = models.IntegerField()

class Crate(models.Model):
    depth = models.IntegerField()
```

`variables.py`:

```py
from typing import TypeVar

from django.db import models
from main import Crate, Shelf

AnyModel = TypeVar("AnyModel", bound=models.Model)
AnyShelf = TypeVar("AnyShelf", bound=Shelf)
Storage = TypeVar("Storage", Shelf, Crate)

def any_model(rows: models.QuerySet[AnyModel]) -> None:
    rows.filter(pk=1)  # ok

    # error: [invalid-field-lookup] "Model `Model` has no field `width`"
    rows.filter(width=1)

def shelves(shelves: models.QuerySet[AnyShelf]) -> None:
    shelves.filter(width=1)  # ok

    # error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
    shelves.filter(nme=1)

def storage(rows: models.QuerySet[Storage], manager: models.Manager[Storage]) -> None:
    rows.filter(pk=1)  # ok

    # error: [invalid-field-lookup] "Model `Crate` has no field `width`"
    rows.filter(width=1)

    # error: [invalid-field-lookup] "Model `Shelf` has no field `depth`"
    manager.filter(depth=1)
```

A variable bound to no model is already an invalid type argument, and leaves the lookup unchecked:

`unbounded.py`:

```py
from typing import TypeVar

from django.db import models

Unbounded = TypeVar("Unbounded")

# error: [invalid-type-arguments]
def unbounded(rows: models.QuerySet[Unbounded]) -> None:
    rows.filter(width=1)
```

`Self` is bound to the class it is used in, so a manager read through `cls` is checked against that
model:

`own_class.py`:

```py
from django.db import models

class PlainManager(models.Manager): ...

class Bin(models.Model):
    width = models.IntegerField()

    plain = PlainManager()

    @classmethod
    def wide(cls) -> None:
        reveal_type(cls.plain)  # revealed: PlainManager[Self@wide]
        cls.plain.filter(width=1)  # ok

        # error: [invalid-field-lookup] "Model `Bin` has no field `nme`"
        cls.plain.filter(nme=1)
```

A queryset class written with a type variable for its model is checked against that variable, the
stubs' own `_Model` included. A class that names no model stands for whichever model it is used
with, and so does a class deriving from either without type arguments, so a lookup inside it isn't
checked:

`classes.py`:

```py
from typing import TypeVar

from django.db import models
from django.db.models.query import _Model, _Row

AnyModel = TypeVar("AnyModel", bound=models.Model)

class OwnQuerySet(models.QuerySet[AnyModel, AnyModel]):
    def wide(self):
        # error: [invalid-field-lookup] "Model `Model` has no field `width` (in lookup `width__gt`)"
        return self.filter(width__gt=1)

class StubParametersQuerySet(models.QuerySet[_Model, _Row]):
    def wide(self):
        # error: [invalid-field-lookup] "Model `Model` has no field `width` (in lookup `width__gt`)"
        return self.filter(width__gt=1)

class PlainQuerySet(models.QuerySet):
    def wide(self):
        return self.filter(width__gt=1)  # ok

class SubPlainQuerySet(PlainQuerySet):
    def wider(self):
        return self.filter(width__gt=2)  # ok

class SubOwnQuerySet(OwnQuerySet):
    def wider(self):
        return self.filter(width__gt=2)  # ok
```

## A queryset method the project overrides

A lookup or a field name is read as django reads it only where the method called is django's own. A
queryset class may override `filter()` or `order_by()` and read its arguments in any way, so a call
of such a method is left alone:

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
from django.db.models.manager import BaseManager as BaseManager, Manager as Manager
from django.db.models.query import QuerySet as QuerySet
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, primary_key: bool = False, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any
from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

from django.db.models.manager import Manager

_To = TypeVar("_To")

class RelatedManager(Manager[_To], Generic[_To]): ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Generic, TypeVar

from django.db.models.query import QuerySet

_T = TypeVar("_T", covariant=True)

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T, _T]: ...

class Manager(BaseManager[_T]):
    def filter(self, *args: object, **kwargs: object) -> QuerySet[_T, _T]: ...
    def order_by(self, *field_names: str) -> QuerySet[_T, _T]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from typing import Generic
from typing_extensions import Self, TypeVar

_Model = TypeVar("_Model", covariant=True)
_Row = TypeVar("_Row", covariant=True, default=_Model)

class QuerySet(Generic[_Model, _Row]):
    def filter(self, *args: object, **kwargs: object) -> Self: ...
    def order_by(self, *field_names: str) -> Self: ...
```

`main.py`:

```py
from django.db import models

class PostQuerySet(models.QuerySet["Post", "Post"]):
    def order_by(self, *aliases: str) -> "PostQuerySet":
        return super().order_by(*[{"newest": "-title"}.get(alias, alias) for alias in aliases])

class PostManager(models.Manager["Post"]):
    def get_queryset(self) -> PostQuerySet:
        return PostQuerySet()

class DraftManager(models.Manager["Post"]):
    def get_queryset(self):
        return super().get_queryset().filter(title="draft")

class Author(models.Model):
    name = models.CharField()

class Post(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Author)

    objects = PostManager()
    drafts = DraftManager()

class Comment(models.Model):
    post = models.ForeignKey(Post)
    body = models.CharField()
```

`PostQuerySet` overrides `order_by()` and inherits `filter()`:

`queryset.py`:

```py
from main import PostQuerySet

PostQuerySet().order_by("newest")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
PostQuerySet().filter(titel="x")
```

A manager's method calls the method of that name on what its `get_queryset()` returns, so that is
the method read:

`manager.py`:

```py
from main import Post

Post.objects.order_by("newest")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
Post.objects.filter(titel="x")

# error: [invalid-field-lookup] "Model `Post` has no field `newest`"
Post.drafts.order_by("newest")
```

Django makes the class of a related manager from the class of the related model's default manager,
one of the managers the model declares, and django's own `Manager` where it declares none:

`related_manager.py`:

```py
from main import Author, Post

Author().post_set.order_by("newest")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
Author().post_set.filter(titel="x")

# error: [invalid-field-lookup] "Model `Comment` has no field `newest`"
Post().comment_set.order_by("newest")
```

## Names a queryset's chain adds

`annotate()`, `alias()` and `values()` give a queryset names beside its model's fields, which the
methods called on it afterwards resolve as django does. Such a queryset is the intersection of its
own type with `DjangoQueryNames`, which holds the names of the expressions the chain added and the
names of its filtered relations.

```toml
[environment]
python = "/.venv"
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.aggregates import Count as Count
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
from django.db.models.manager import BaseManager as BaseManager, Manager as Manager
from django.db.models.query import QuerySet as QuerySet
from django.db.models.query_utils import FilteredRelation as FilteredRelation, Q as Q
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/aggregates.pyi`:

```pyi
class Aggregate:
    name: str | None
    @property
    def default_alias(self) -> str: ...
    def get_source_expressions(self) -> list[object]: ...

class Count(Aggregate):
    def __init__(self, expression: str) -> None: ...
```

The stubs don't say an aggregate's `name`, which django's own module does:

`/.venv/<path-to-site-packages>/django/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/models/__init__.py`:

```py
```

`/.venv/<path-to-site-packages>/django/db/models/aggregates.py`:

```py
class Aggregate:
    name = None

    def __init__(self, *expressions):
        self.source_expressions = list(expressions)

    def get_source_expressions(self):
        return self.source_expressions

    @property
    def default_alias(self):
        return "%s__%s" % (self.source_expressions[0], self.name.lower())

class Count(Aggregate):
    name = "Count"

    def __init__(self, expression, filter=None):
        super().__init__(expression)
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query_utils.pyi`:

```pyi
from typing import Any

class Q:
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...

class FilteredRelation:
    def __init__(self, relation_name: str, *, condition: Q = ...) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any, ClassVar
from typing_extensions import Self

from django.db.models.manager import Manager

class Model:
    pk: Any
    objects: ClassVar[Manager[Self]]
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, primary_key: bool = False, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any
from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/manager.pyi`:

```pyi
from typing import Any, Generic, TypeVar

from django.db.models.query import QuerySet

_T = TypeVar("_T", covariant=True)

class BaseManager(Generic[_T]):
    def get_queryset(self) -> QuerySet[_T, _T]: ...

class Manager(BaseManager[_T]):
    def all(self) -> QuerySet[_T, _T]: ...
    def annotate(self, *args: Any, **kwargs: Any) -> QuerySet[_T, _T]: ...
    def alias(self, *args: Any, **kwargs: Any) -> QuerySet[_T, _T]: ...
    def values(self, *fields: str, **expressions: Any) -> QuerySet[_T, dict[str, Any]]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/query.pyi`:

```pyi
from collections.abc import Iterator
from typing import Any, Generic
from typing_extensions import Self, TypeVar

_Model = TypeVar("_Model", covariant=True)
_Row = TypeVar("_Row", covariant=True, default=_Model)

class QuerySet(Generic[_Model, _Row]):
    def __iter__(self) -> Iterator[_Row]: ...
    def annotate(self, *args: Any, **kwargs: Any) -> Self: ...
    def alias(self, *args: Any, **kwargs: Any) -> Self: ...
    def values(self, *fields: str, **expressions: Any) -> QuerySet[_Model, dict[str, Any]]: ...
    def filter(self, *args: object, **kwargs: object) -> Self: ...
    def order_by(self, *field_names: str) -> Self: ...
    def only(self, *fields: str) -> Self: ...
    def select_related(self, *fields: str) -> Self: ...
    def update(self, **kwargs: Any) -> int: ...
```

`main.py`:

```py
from typing_extensions import Self

from django.db import models
from django.db.models import Count

class PostQuerySet(models.QuerySet["Post", "Post"]):
    def titled(self) -> Self:
        return self.filter(title="x")

    def counted(self):
        return self.annotate(n=Count("id"))

class Author(models.Model):
    name = models.CharField()

class Post(models.Model):
    title = models.CharField()
    author = models.ForeignKey(Author)
```

A lookup, an ordering and a `values()` column resolve a name `annotate()` added before the model's
fields. The names are closed where each call wrote them out: another name is still one the model
must have. `only()` and `update()` read the model's fields alone, so django refuses an added name
there.

`annotate.py`:

```py
from django.db.models import Count
from main import Post

counted = Post.objects.annotate(n=Count("id"))
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Literal["n"], Never, Never, <Protocol with members 'n'>]
reveal_type(counted)

counted.order_by("n", "-n", "title")  # ok
counted.filter(n__gt=1)  # ok
counted.values("n")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
counted.order_by("titel")
# error: [invalid-field-lookup] "Model `Post` has no field `m`"
counted.filter(m=1)
# error: [invalid-field-lookup] "Model `Post` has no field `n`"
counted.only("n")
# error: [invalid-field-lookup] "Model `Post` has no field `n`"
counted.update(n=1)
```

Each call adds to the names the chain has, and a row keeps the types of its model's attributes:

`rows.py`:

```py
from django.db.models import Count
from main import Post

counted = Post.objects.annotate(n=Count("id"))
twice = counted.filter(title="x").annotate(m=Count("id"))
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Literal["n", "m"], Never, Never, <Protocol with members 'm', 'n'>]
reveal_type(twice)
twice.filter(n=1, m=2)  # ok

for post in counted:
    reveal_type(post.title)  # revealed: str
```

`alias()` and the keywords of `values()` add names as `annotate()` does, and `annotate()` adds them
to a queryset of `values()` rows:

`alias_and_values.py`:

```py
from django.db.models import Count
from main import Post

Post.objects.alias(n=Count("id")).order_by("-n")  # ok
Post.objects.values(lowered=Count("id")).order_by("lowered")  # ok
Post.objects.values("author").annotate(c=Count("id")).order_by("c")  # ok
Post.objects.annotate(n=Count("id")).values("title").order_by("n")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `nn`"
Post.objects.values("author").annotate(c=Count("id")).order_by("nn")
```

A `FilteredRelation` is a relation under another name: a path continues through it, and
`select_related()` follows it, which it does no other added name.

`filtered_relation.py`:

```py
from django.db.models import Count, FilteredRelation, Q
from main import Post

by_a = Post.objects.annotate(fa=FilteredRelation("author", condition=Q(author__name="a")))
reveal_type(by_a)  # revealed: QuerySet[Post, Post] & DjangoQueryNames[Never, Literal["fa"], Never, object]

by_a.filter(fa__name="x")  # ok
by_a.order_by("fa__name")  # ok
by_a.select_related("fa")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `fb` (in `select_related`)"
by_a.select_related("fb")
# error: [invalid-field-lookup] "Model `Post` has no field `n` (in `select_related`)"
Post.objects.annotate(n=Count("id")).select_related("n")
```

A positional expression is named by its `default_alias`, so `Count("id")` adds `id__count`. The
names of a `**` argument come from a mapping, so a queryset given one has names that aren't known,
and a name the model doesn't have isn't reported where the method reads added names. A method
reading the model alone still reports one:

`unknown_names.py`:

```py
from django.db.models import Count
from main import Post

named_by_expression = Post.objects.annotate(Count("id"))
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Literal["id__count"], Never, Never, <Protocol with members 'id__count'>]
reveal_type(named_by_expression)
named_by_expression.order_by("id__count")  # ok

def f(names: dict[str, Count]):
    named_by_mapping = Post.objects.annotate(**names)
    # revealed: QuerySet[Post, Post] & DjangoQueryNames[str, str, Never, object]
    reveal_type(named_by_mapping)
    named_by_mapping.filter(n=1)  # ok
    named_by_mapping.select_related("n")  # ok

# error: [invalid-field-lookup] "Model `Author` has no field `nme`"
named_by_expression.order_by("author__nme")
# error: [invalid-field-lookup] "Model `Post` has no field `total`"
named_by_expression.only("total")
```

The names follow a queryset through the methods of its own class, and out of a method that adds them
where its return type is inferred:

`queryset_class.py`:

```py
from django.db.models import Count
from main import Post, PostQuerySet

counted = PostQuerySet().annotate(n=Count("id")).titled()
# revealed: PostQuerySet & DjangoQueryNames[Literal["n"], Never, Never, <Protocol with members 'n'>]
reveal_type(counted)
counted.order_by("n")  # ok

PostQuerySet().counted().order_by("n")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `nn`"
PostQuerySet().counted().order_by("nn")
```

## Many-to-many reverse accessors

The reverse of a `ManyToManyField` is a `ManyRelatedManager` on the target model, honoring
`related_name`.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ManyToManyField as ManyToManyField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class Model:
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar
from django.db.models.fields import Field
from django.db.models.fields.related_descriptors import ManyRelatedManager

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ManyToManyField(Field[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, **kwargs: Any) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> ManyRelatedManager[_To, _Through]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ManyRelatedManager(Generic[_To, _Through]):
    def count(self) -> int: ...
```

`main.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField()

class Book(models.Model):
    contributors = models.ManyToManyField(Author)
    editors = models.ManyToManyField(Author, related_name="edited")

author = Author()
reveal_type(author.book_set)  # revealed: ManyRelatedManager[Book, Unknown]
reveal_type(author.book_set.count())  # revealed: int
reveal_type(author.edited)  # revealed: ManyRelatedManager[Book, Unknown]
```

## The user model `AUTH_USER_MODEL` names

django-stubs declare the user model as `AbstractBaseUser`, through an alias their mypy plugin
refines to the model the `AUTH_USER_MODEL` setting names. The checker refines it the same way, to
the model django's app registry finds by the setting's `"app_label.Model"`: so `get_user_model()`
returns that model, and `request.user` is an instance of it or an `AnonymousUser`.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club"]
AUTH_USER_MODEL = "club.Member"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser
from django.db import models

class Member(AbstractBaseUser):
    nickname = models.CharField()

from club.notes import Note
```

`club/views.py`:

```py
from django.contrib.auth import get_user_model
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[Member]
reveal_type(get_user_model()().nickname)  # revealed: str

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: Member | AnonymousUser
    if request.user.is_authenticated:
        reveal_type(request.user)  # revealed: Member
        reveal_type(request.user.nickname)  # revealed: str
```

A relation field whose `to` is the setting points at that model, as django resolves the setting once
every model is registered. The model gets the relation's reverse accessor too.

`club/notes.py`:

```py
from django.conf import settings
from django.db import models

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL, related_name="notes")
    editor = models.ForeignKey(settings.AUTH_USER_MODEL, null=True)
```

`club/admin.py`:

```py
from club.models import Member, Note

def _(note: Note, member: Member):
    reveal_type(note.owner)  # revealed: Member
    reveal_type(note.owner.nickname)  # revealed: str
    reveal_type(note.editor)  # revealed: Member | None
    reveal_type(member.notes)  # revealed: RelatedManager[Note]
```

## The user model of a module the app's models module imports

django registers each model python creates as it imports an installed app's models module, so a
model a module it imports declares is the app's.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club"]
AUTH_USER_MODEL = "club.Member"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from club.people import Member
```

`club/people.py`:

```py
from django.contrib.auth.models import AbstractBaseUser
from django.db import models

class Member(AbstractBaseUser):
    nickname = models.CharField()
```

`club/views.py`:

```py
from django.contrib.auth import get_user_model

reveal_type(get_user_model())  # revealed: type[Member]
```

## The user model of another app's label

A model's `Meta.app_label` makes it a model of the app with that label, wherever its module is.
django finds it in that app's `models` module.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club", "people"]
AUTH_USER_MODEL = "people.Member"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser

class Member(AbstractBaseUser):
    class Meta:
        app_label = "people"
```

`people/__init__.py`:

```py
```

`people/models.py`:

```py
from club.models import Member
```

`club/views.py`:

```py
from django.contrib.auth import get_user_model

reveal_type(get_user_model())  # revealed: type[Member]
```

## The user model where the project names no settings module

Without a settings module there is no app registry to find the model in, and the stubs' types stand.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser
from django.db import models

class Member(AbstractBaseUser):
    nickname = models.CharField()
```

`club/views.py`:

```py
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL)

reveal_type(Note().owner)  # revealed: Unknown
```

## The user model where the setting names no model

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`AUTH_USER_MODEL` may name a model no installed app has, or the label of no installed app, or an
abstract model, all of which django refuses, or hold a value that can't be read. The stubs' types
stand for each. `manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club"]
AUTH_USER_MODEL = "club.Nobody"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser
from django.db import models

class Member(AbstractBaseUser):
    nickname = models.CharField()
```

`club/views.py`:

```py
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL)

reveal_type(Note().owner)  # revealed: Unknown
```

## The user model of an app that isn't installed

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`apps.get_model` finds a model by its app, which has to be installed, whatever label models give
themselves. `manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club"]
AUTH_USER_MODEL = "people.Member"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser

class Member(AbstractBaseUser):
    class Meta:
        app_label = "people"
```

`club/views.py`:

```py
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL)

reveal_type(Note().owner)  # revealed: Unknown
```

## A user model setting naming a model of another app

A model one app's `models` module imports from another app's is a model of the other app, and the
first app has no model of its name.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club", "people"]
AUTH_USER_MODEL = "people.Member"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser
from django.db import models

class Member(AbstractBaseUser):
    nickname = models.CharField()
```

`people/__init__.py`:

```py
```

`people/models.py`:

```py
from club.models import Member
```

`club/views.py`:

```py
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL)

reveal_type(Note().owner)  # revealed: Unknown
```

## An abstract user model

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club"]
AUTH_USER_MODEL = "club.Member"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser

class Member(AbstractBaseUser):
    class Meta:
        abstract = True
```

`club/views.py`:

```py
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL)

reveal_type(Note().owner)  # revealed: Unknown
```

## A user model setting that can't be read

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
import os

INSTALLED_APPS = ["club"]
AUTH_USER_MODEL = os.environ["USER_MODEL"]
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser
from django.db import models

class Member(AbstractBaseUser):
    nickname = models.CharField()
```

`club/views.py`:

```py
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL)

reveal_type(Note().owner)  # revealed: Unknown
```

## A user model setting with a model name only

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any

from django.db.models.fields import Field, _ST, _GT

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")

class RelatedManager(Generic[_To]):
    def most_recent(self) -> _To: ...
```

`/.venv/<path-to-site-packages>/django-stubs/conf/__init__.pyi`:

```pyi
from typing import Any

class LazySettings:
    def __getattr__(self, name: str) -> Any: ...

settings: LazySettings
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/__init__.pyi`:

```pyi
from django.contrib.auth.models import _UserModel

def get_user_model() -> _UserModel: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/base_user.pyi`:

```pyi
from typing import Literal

from django.db import models

class AbstractBaseUser(models.Model):
    @property
    def is_authenticated(self) -> Literal[True]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/contrib/auth/models.pyi`:

```pyi
from typing import Literal, TypeAlias

from django.contrib.auth.base_user import AbstractBaseUser as AbstractBaseUser

# the placeholder the stubs' mypy plugin refines to the model `AUTH_USER_MODEL` names
_User: TypeAlias = AbstractBaseUser
_UserModel: TypeAlias = type[_User]
_AnyUser: TypeAlias = _User | AnonymousUser

class AnonymousUser:
    @property
    def is_authenticated(self) -> Literal[False]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/http/__init__.pyi`:

```pyi
from django.http.request import HttpRequest as HttpRequest
```

`/.venv/<path-to-site-packages>/django-stubs/http/request.pyi`:

```pyi
from django.contrib.auth.models import _AnyUser

class HttpRequest:
    user: _AnyUser
```

`get_user_model()` takes `AUTH_USER_MODEL` as an `"app_label.Model"`, and refuses a name without its
app label. `manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club"]
AUTH_USER_MODEL = "Member"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.contrib.auth.models import AbstractBaseUser
from django.db import models

class Member(AbstractBaseUser):
    nickname = models.CharField()
```

`club/views.py`:

```py
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL)

reveal_type(Note().owner)  # revealed: Unknown
```

## A relation field whose `to` is a string

A relation field can name its model by a string: `"self"` is the model the field is contributed to,
`"Model"` a model of that model's own app, and `"app_label.Model"` one of the app with that label.
django resolves the string by its app registry once every model is registered, finding the model by
its name in lower case, so the field reads as one given that model class. A string `through` names
the intermediate model the same way.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey, ManyToManyField as ManyToManyField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, primary_key: bool = False, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar

from django.db.models.fields import Field, _ST, _GT
from django.db.models.fields.related_descriptors import ManyRelatedManager

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...

class ManyToManyField(Field[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, through: Any = None, **kwargs: Any) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> ManyRelatedManager[_To, _Through]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ManyRelatedManager(Generic[_To, _Through]):
    def first(self) -> _To: ...
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club", "people"]
```

`club/__init__.py`:

```py
```

`people/__init__.py`:

```py
```

`people/models.py`:

```py
from django.db import models

class Person(models.Model):
    name = models.CharField()
```

`club/models.py`:

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField()

class Thing(models.Model):
    shelf = models.ForeignKey("Shelf")
    labelled = models.ForeignKey("club.Shelf", related_name="+")
    parent = models.ForeignKey("self", null=True)
    owner = models.ForeignKey("people.person")
    keepers = models.ManyToManyField("people.Person", related_name="kept_things")

class Membership(models.Model):
    club = models.ForeignKey("Club")
    person = models.ForeignKey("people.Person")

class Club(models.Model):
    members = models.ManyToManyField("people.Person", through="Membership")

from club.extra import Extra, Visitor
```

`club/views.py`:

```py
from club.models import Club, Membership, Thing

thing = Thing()
reveal_type(thing.shelf)  # revealed: Shelf
reveal_type(thing.labelled)  # revealed: Shelf
reveal_type(thing.parent)  # revealed: Thing | None
reveal_type(thing.owner)  # revealed: Person
reveal_type(thing.keepers)  # revealed: ManyRelatedManager[Person, Unknown]
reveal_type(thing.shelf_id)  # revealed: int
reveal_type(thing.parent_id)  # revealed: int | None

reveal_type(Club().members)  # revealed: ManyRelatedManager[Person, Membership]
reveal_type(Membership().club)  # revealed: Club
```

A model registered to an app is found in that app's `models` module, and a name without a label in
the app of the model declaring the field, whether that is the app containing its module or the one
its `Meta.app_label` names. The module declaring the field has run by the time django resolves it,
so a model it defines is found there too:

`club/extra.py`:

```py
from django.db import models

class Extra(models.Model):
    shelf = models.ForeignKey("Shelf")
    sibling = models.ForeignKey("ExtraSibling")

class ExtraSibling(models.Model):
    pass

class Visitor(models.Model):
    person = models.ForeignKey("Person")

    class Meta:
        app_label = "people"
```

`club/tests.py`:

```py
from club.extra import Extra, Visitor

reveal_type(Extra().shelf)  # revealed: Shelf
reveal_type(Extra().sibling)  # revealed: ExtraSibling
reveal_type(Visitor().person)  # revealed: Person
```

## A string `to` the app registry holds no model for

A field keeps the stubs' gradual types where which model its string names can't be told, or django
refuses the one it names.

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey, ManyToManyField as ManyToManyField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, primary_key: bool = False, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar

from django.db.models.fields import Field, _ST, _GT
from django.db.models.fields.related_descriptors import ManyRelatedManager

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...

class ManyToManyField(Field[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, through: Any = None, **kwargs: Any) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> ManyRelatedManager[_To, _Through]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ManyRelatedManager(Generic[_To, _Through]):
    def first(self) -> _To: ...
```

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["club"]
SWAPPED_SHELF = "club.Replacement"
```

`club/__init__.py`:

```py
```

`club/models.py`:

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField()

class Base(models.Model):
    class Meta:
        abstract = True

class Refused(models.Model):
    missing = models.ForeignKey("Missing")
    # error: [invalid-model-definition] "Field defines a relation with model `nowhere.Shelf`, whose app `nowhere` isn't installed"
    uninstalled = models.ForeignKey("nowhere.Shelf")
    dotted = models.ForeignKey("club.models.Shelf")
    # error: [invalid-model-definition] "Field defines a relation with model `Base`, which is abstract"
    abstract = models.ForeignKey("club.Base")

class Swappable(models.Model):
    class Meta:
        swappable = "SWAPPED_SHELF"

class Replacement(models.Model):
    pass

class ToSwapped(models.Model):
    swapped = models.ForeignKey("club.Swappable")
    replacement = models.ForeignKey("club.Replacement")

class Tree(models.Model):
    parent = models.ForeignKey("self", null=True)
    shelf = models.ForeignKey("Shelf")

    class Meta:
        abstract = True

class Folder(Tree):
    pass
```

A name no model of the app has, a label no installed app has, a name with a second dot, and an
abstract model, are all refused by django:

`club/views.py`:

```py
from club.models import Refused

refused = Refused()
reveal_type(refused.missing)  # revealed: Unknown
reveal_type(refused.uninstalled)  # revealed: Unknown
reveal_type(refused.dotted)  # revealed: Unknown
reveal_type(refused.abstract)  # revealed: Unknown
```

So is a model its `swappable` setting swaps out for another, as `auth.User` is when
`AUTH_USER_MODEL` names a model of the project's:

`club/admin.py`:

```py
from club.models import ToSwapped

reveal_type(ToSwapped().swapped)  # revealed: Unknown
reveal_type(ToSwapped().replacement)  # revealed: Replacement
```

A field of an abstract model is contributed to each concrete model inheriting it, and django
resolves its string against each of those in turn, each in its own app. The field is not pinned to
one of them:

`club/tests.py`:

```py
from club.models import Folder

reveal_type(Folder().parent)  # revealed: Unknown
reveal_type(Folder().shelf)  # revealed: Unknown
```

Nor is a field made anywhere but as the value a class body assigns, which django may contribute to
any model, or to none:

`club/fields.py`:

```py
from django.db import models

PARENT = models.ForeignKey("self")
reveal_type(PARENT)  # revealed: ForeignKey[Unknown, Unknown]

class Spares(models.Model):
    spares = [models.ForeignKey("self")]

reveal_type(Spares.spares)  # revealed: list[ForeignKey[Unknown, Unknown]]
```

## A string `to` where the project names no settings module

Without a settings module the installed apps can't be told, so neither can the app a name without a
label is looked up in. `"self"` needs no app registry:

```toml
[environment]
python = "/.venv"
```

`/.venv/<path-to-site-packages>/django-stubs/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/__init__.pyi`:

```pyi
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/__init__.pyi`:

```pyi
from django.db.models.base import Model as Model
from django.db.models.fields import Field as Field, IntegerField as IntegerField, CharField as CharField
from django.db.models.fields.related import ForeignKey as ForeignKey, ManyToManyField as ManyToManyField
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/base.pyi`:

```pyi
from typing import Any

class ModelBase(type): ...

class Model(metaclass=ModelBase):
    pk: Any
    def __init__(self, *args: Any, **kwargs: Any) -> None: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/__init__.pyi`:

```pyi
from typing import Any, Generic, TypeVar

_ST = TypeVar("_ST", contravariant=True)
_GT = TypeVar("_GT", covariant=True)

class Field(Generic[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, *args: Any, primary_key: bool = False, null: bool = False, **kwargs: Any) -> None: ...
    def __set__(self, instance: Any, value: _ST) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> _GT: ...

class IntegerField(Field[_ST, _GT]):
    _pyi_private_set_type: int | str
    _pyi_private_get_type: int

class CharField(Field[_ST, _GT]):
    _pyi_private_set_type: str | int
    _pyi_private_get_type: str
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related.pyi`:

```pyi
from typing import Any, Generic, TypeVar

from django.db.models.fields import Field, _ST, _GT
from django.db.models.fields.related_descriptors import ManyRelatedManager

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ForeignKey(Field[_ST, _GT]):
    _pyi_private_set_type: Any
    _pyi_private_get_type: Any
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, null: bool = False, **kwargs: Any) -> None: ...

class ManyToManyField(Field[Any, Any], Generic[_To, _Through]):
    def __init__(self, to: Any, *args: Any, related_name: str | None = None, through: Any = None, **kwargs: Any) -> None: ...
    def __get__(self, instance: Any, owner: Any) -> ManyRelatedManager[_To, _Through]: ...
```

`/.venv/<path-to-site-packages>/django-stubs/db/models/fields/related_descriptors.pyi`:

```pyi
from typing import Generic, TypeVar

_To = TypeVar("_To")
_Through = TypeVar("_Through")

class ManyRelatedManager(Generic[_To, _Through]):
    def first(self) -> _To: ...
```

`main.py`:

```py
from django.db import models

class Shelf(models.Model):
    pass

class Thing(models.Model):
    parent = models.ForeignKey("self")
    shelf = models.ForeignKey("Shelf")
    labelled = models.ForeignKey("main.Shelf")

thing = Thing()
reveal_type(thing.parent)  # revealed: Thing
reveal_type(thing.shelf)  # revealed: Unknown
reveal_type(thing.labelled)  # revealed: Unknown
```
