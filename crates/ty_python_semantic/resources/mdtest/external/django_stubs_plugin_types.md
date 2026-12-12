# Django stubs that leave field types to their mypy plugin

Up to 6.0, `django-stubs` leave the types a field sets and gets to their mypy plugin, declaring them
on each field class as `_pyi_private_set_type` and `_pyi_private_get_type` markers. They declare the
`objects` manager on `Model`, managers are generic over their model alone, and the fields of
`AbstractUser` are bound to fields rather than declared. ty's dedicated django support re-derives
what the plugin makes of them. The newest stubs are covered in `django.md` and
`django_stubs_type_parameter_defaults.md`.

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django==6.0.7", "django-stubs==6.0.7"]
```

## Model definition and manager

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

reveal_type(Author.objects)  # revealed: Manager[Author]
reveal_type(Author.objects.get(pk=1))  # revealed: Author
reveal_type(Author.objects.filter(name="x"))  # revealed: QuerySet[Author, Author]
reveal_type(Author.objects.first())  # revealed: Author | None

author = Author.objects.get(pk=1)
reveal_type(author.save())  # revealed: None
reveal_type(Author.DoesNotExist)  # revealed: type[ObjectDoesNotExist]
reveal_type(Author.MultipleObjectsReturned)  # revealed: type[MultipleObjectsReturned]
```

## Managers made from a queryset

`as_manager()` and `from_queryset()` make the manager class django makes at runtime, with the
queryset's methods, and every method that reaches the queryset returns the queryset class. A model's
own manager is not checked against the `objects` manager the stubs declare on `Model`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```py
from django.db import models

class ItemQuerySet(models.QuerySet["Item"]):
    def cheap(self) -> "ItemQuerySet":
        return self.filter(price__lt=10)

class ItemManager(models.Manager.from_queryset(ItemQuerySet)):
    def priced(self, price: int) -> ItemQuerySet:
        return self.filter(price=price)

class Item(models.Model):
    price = models.IntegerField()

    objects = ItemQuerySet.as_manager()
    via_from_queryset = models.Manager.from_queryset(ItemQuerySet)()
    subclassed = ItemManager()

reveal_type(Item.objects)  # revealed: ManagerFromItemQuerySet[Item]
reveal_type(Item.objects.cheap())  # revealed: ItemQuerySet
reveal_type(Item.objects.filter(price=1).cheap())  # revealed: ItemQuerySet
reveal_type(Item.objects.get(pk=1))  # revealed: Item
reveal_type(Item.via_from_queryset.cheap())  # revealed: ItemQuerySet
reveal_type(Item.subclassed.priced(1).cheap())  # revealed: ItemQuerySet

# django marks `QuerySet.delete` `queryset_only = True`
# error: [missing-attribute] "Object of type `ManagerFromItemQuerySet[Item]` has no attribute `delete`"
Item.objects.delete()

# error: [invalid-field-lookup] "Model `Item` has no field `nme`"
Item.objects.cheap().filter(nme=1)
```

## The model of a manager

Reading a manager through a model gives a copy of it whose `model` is that model, so a manager whose
class is generic over its model is a manager of the model it is read through, whatever its type
arguments say. A model inheriting the manager reads it as its own:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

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

class WideShelf(Shelf):
    pass

reveal_type(Shelf.stock)  # revealed: Manager[Shelf]
reveal_type(Shelf.stock.filter(width=1))  # revealed: QuerySet[Shelf, Shelf]
reveal_type(Shelf.custom.get(pk=1))  # revealed: Shelf
reveal_type(WideShelf.stock)  # revealed: Manager[WideShelf]

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.stock.filter(nme=1)

# error: [invalid-field-lookup] "Model `WideShelf` has no field `nme`"
WideShelf.custom.filter(nme=1)
```

## A queryset or manager class that doesn't name its model

A queryset or manager class whose base is written without type arguments is generic over the model,
as django-stubs' mypy plugin reads it, and so is the class `from_queryset()` makes. A manager read
through a model is then of that model, and so are the querysets it hands out:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```py
from django.db import models

class PublishedQuerySet(models.QuerySet):
    def published(self):
        return self.filter(status="published")

class PublishedManager(models.Manager):
    def get_queryset(self):
        return super().get_queryset().filter(status="published")

class Post(models.Model):
    status = models.CharField(max_length=10)

    objects = PublishedQuerySet.as_manager()
    via_from_queryset = models.Manager.from_queryset(PublishedQuerySet)()
    published_posts = PublishedManager()

reveal_type(Post.objects)  # revealed: ManagerFromPublishedQuerySet[Post]
reveal_type(Post.objects.published())  # revealed: PublishedQuerySet[Post, Post]
reveal_type(Post.objects.get(pk=1))  # revealed: Post
reveal_type(Post.via_from_queryset.model)  # revealed: type[Post]
reveal_type(Post.published_posts)  # revealed: PublishedManager[Post]
reveal_type(Post.published_posts.get(pk=1))  # revealed: Post

# error: [invalid-field-lookup] "Model `Post` has no field `stat`"
Post.objects.published().filter(stat="draft")

# error: [invalid-field-lookup] "Model `Post` has no field `stat`"
Post.published_posts.filter(stat="draft")
```

## Field descriptor reads

Unannotated field assignments get their descriptor specialization pinned at the constructor call
(from the stubs' own `_pyi_private_set_type` / `_pyi_private_get_type` markers), so instance reads
resolve through the ordinary descriptor protocol:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()
    birthday = models.DateField(null=True)

reveal_type(Author.name)  # revealed: _FieldDescriptor[CharField[str | int | Combinable, str]]

author = Author.objects.get(pk=1)
reveal_type(author.name)  # revealed: str
reveal_type(author.age)  # revealed: int
reveal_type(author.birthday)  # revealed: date | None
```

A class that declares only one of the markers has the other `Field` declares, `Any`: a
`DurationField` and a `BinaryField` declare only their get type, so they read as it, and are
assigned anything:

```py
from django.db import models

class Clip(models.Model):
    length = models.DurationField()
    data = models.BinaryField(null=True)

clip = Clip.objects.get(pk=1)
reveal_type(clip.length)  # revealed: timedelta
reveal_type(clip.data)  # revealed: bytes | memoryview[int] | None
clip.length = "1 day"  # ok
```

## Field descriptor writes

The pinned specialization also drives `__set__` checking:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    birthday = models.DateField(null=True)

author = Author.objects.get(pk=1)
author.name = "x"
author.name = 3  # coerced by django
author.birthday = None

# error: [invalid-assignment]
author.name = None
```

## Nullable fields

`null=True` adds `None` to the field's value type.

```py
from django.db import models

class Book(models.Model):
    title = models.CharField(max_length=200, null=True)
    pages = models.IntegerField(null=True)

def _(book: Book):
    reveal_type(book.title)  # revealed: str | None
    reveal_type(book.pages)  # revealed: int | None
```

## Foreign keys

The `to=` model is substituted for the dynamic parts of the relation field's marker types:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    editor = models.ForeignKey(Author, on_delete=models.CASCADE, null=True, related_name="edited_books")
    contributors = models.ManyToManyField(Author, related_name="contributed_books")

book = Book.objects.get(pk=1)
reveal_type(book.author)  # revealed: Author
reveal_type(book.editor)  # revealed: Author | None
reveal_type(book.contributors)  # revealed: ManyRelatedManager[Author, Unknown]
reveal_type(book.contributors.all())  # revealed: QuerySet[Author, Author]

author = Author.objects.get(pk=1)
book.author = author

# error: [invalid-assignment]
book.author = 1
```

## Dynamic field facts degrade gracefully

Without a settings module, the installed apps can't be told, so neither can the model a string `to=`
other than `"self"` names. Neither can a non-literal `null=` be resolved statically. The field keeps
its unpinned `Unknown` specialization instead of guessing:

```py
from django.db import models

def flag() -> bool:
    return True

class Author(models.Model):
    name = models.CharField(max_length=100, null=flag())

class Book(models.Model):
    author = models.ForeignKey("Author", on_delete=models.CASCADE)

author = Author.objects.get(pk=1)
book = Book.objects.get(pk=1)
reveal_type(author.name)  # revealed: Unknown
reveal_type(book.author)  # revealed: Unknown
```

## Automatic primary key

Django adds an integer `id` field when no primary key is declared. The `pk` attribute is an alias
for the primary key.

```py
from django.db import models

class Book(models.Model):
    title = models.CharField()

reveal_type(Book.pk)  # revealed: property

def _(book: Book):
    reveal_type(book.id)  # revealed: int
    reveal_type(book.pk)  # revealed: int

    # `pk` is assigned whatever the automatic `AutoField` is: the stubs' `IntegerField` also takes
    # a `float` or a `str`, which django converts when it saves
    book.pk = models.F("id")
    book.pk = "1"
    book.pk = object()  # error: [invalid-assignment]
    book.id = object()  # error: [invalid-assignment]
```

To save a copy of a model instance, Django lets you clear its automatic primary key.

```py
def copy_book(book: Book):
    # TODO: Allow clearing the automatic primary key. See https://github.com/astral-sh/ty/issues/4932
    book.pk = None  # error: [invalid-assignment]
    book._state.adding = True
    book.save()

    reveal_type(book.pk)  # revealed: int
    reveal_type(book.id)  # revealed: int

def _(book: Book, key: int | None):
    # TODO: Allow clearing the key through `id` and assigning an optional integer.
    book.id = None  # error: [invalid-assignment]
    book.pk = key  # error: [invalid-assignment]
```

A subclass inherits the primary key behavior of its parent.

```py
class Ebook(Book):
    pass

def _(ebook: Ebook):
    reveal_type(ebook.id)  # revealed: int
```

## The class of the automatic key

Django makes the automatic `id` of a model from the field class the `default_auto_field` of its
app's config names, which is the `DEFAULT_AUTO_FIELD` setting unless the config gives its own, so
the key is assigned what that class takes. These stubs' `BigAutoField` takes what `IntegerField`
does, a `float` included, where their `AutoField` declares a narrower type that leaves it out:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet", "boxes.apps.BoxesConfig"]
DEFAULT_AUTO_FIELD = "django.db.models.BigAutoField"
```

`boxes/__init__.py`:

```py
```

`boxes/apps.py`:

```py
from django.apps import AppConfig

class BoxesConfig(AppConfig):
    name = "boxes"
    default_auto_field = "django.db.models.AutoField"
```

`boxes/models.py`:

```py
from django.db import models

class Box(models.Model):
    name = models.CharField(max_length=10)
```

```py
from django.db import models
from boxes.models import Box

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class Bin(models.Model):
    id = models.BigAutoField(primary_key=True)

def _(shelf: Shelf, bin: Bin, box: Box):
    shelf.id = 1.5  # ok
    shelf.pk = 1.5  # ok
    bin.id = 1.5  # ok
    box.id = "1"  # ok

    shelf.id = b"1"  # error: [invalid-assignment]
    box.id = 1.5  # error: [invalid-assignment]
    box.pk = 1.5  # error: [invalid-assignment]
```

## Reverse accessors

`author.book_set` is defined by `Book`, not `Author`: ty synthesizes reverse accessors from the
relation fields declared to a model.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    editor = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="edited")
    proofreader = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="+")

class Profile(models.Model):
    author = models.OneToOneField(Author, on_delete=models.CASCADE)

author = Author.objects.get(pk=1)
reveal_type(author.book_set)  # revealed: RelatedManager[Book]
reveal_type(author.book_set.all())  # revealed: QuerySet[Book, Book]
reveal_type(author.edited)  # revealed: RelatedManager[Book]
reveal_type(author.profile)  # revealed: Profile

# `related_name="+"` disables the reverse accessor
# error: [missing-attribute]
author.proofreader_set
```

## A user model removing a field

These stubs bind the fields of `AbstractUser` and `AbstractBaseUser` to fields, as django does, and
a user model may remove one with `None`:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.contenttypes", "django.contrib.auth", "mdtest_snippet"]
```

```py
from django.contrib.auth.models import AbstractUser

class EmailUser(AbstractUser):
    username = None  # ok
    last_login = None  # ok

EmailUser(password="x")  # ok

# error: [invalid-field-lookup] "Model `EmailUser` has no field `username`"
EmailUser.objects.filter(username="x")

# error: [unknown-argument] "Argument `last_login` does not match any known parameter"
EmailUser(last_login=None)
```
