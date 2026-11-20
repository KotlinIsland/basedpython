# Django

Types come from the `django-stubs` PEP 561 package. The stubs are designed around their mypy plugin;
these tests record what works plugin-free, and what ty's dedicated django support re-derives (see
`docs/basedpython/frameworks/django.md`).

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django==6.0.7", "django-stubs==6.0.7"]
```

## Basic model

Define a basic model by subclassing Django's `Model`:

```py
from datetime import date
from django.db import models

class Book(models.Model):
    title = models.CharField(max_length=200)
    published = models.DateField()
    pages = models.IntegerField()
```

Create an instance of this model:

```py
book = Book(
    title="The Hitchhiker's Guide to the Galaxy",
    published=date(1979, 10, 12),
    pages=180,
)

book.save()
```

Attribute access yields types based on the field definitions:

```py
reveal_type(book.title)  # revealed: str
reveal_type(book.published)  # revealed: date
reveal_type(book.pages)  # revealed: int
```

Attribute assignments are checked against the field's *input* type. Django parses an ISO-formatted
date string itself, so a date field accepts one:

```py
book.title = "The Restaurant at the End of the Universe"
book.pages = 208
book.published = "1980-10-12"

book.pages = models.F("pages") + 1

book.published = 123  # error: [invalid-assignment]
book.pages = None  # error: [invalid-assignment]
```

Fields can be omitted during construction (and assigned before saving), so this is also fine:

```py
Book(
    title="The Hitchhiker's Guide to the Galaxy",
    pages=180,
)
```

Invalid field types lead to a type error:

```py
Book(
    title="The Hitchhiker's Guide to the Galaxy",
    published=123,  # error: [invalid-argument-type]
    pages=180,
)
```

Unrecognized keyword arguments also lead to an error:

```py
Book(
    title="The Hitchhiker's Guide to the Galaxy",
    publised=date(1979, 10, 12),  # error: [unknown-argument]
    pages=180,
)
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
    editor = models.ForeignKey(Author, on_delete=models.CASCADE, null=True)
    contributors = models.ManyToManyField(Author)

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

A string `to=` (lazy reference) or a non-literal `null=` cannot be resolved statically; the field
keeps its unpinned `Unknown` specialization instead of guessing:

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

## Primary keys

### Synthesized from the field list

The auto `id` primary key, the `pk` alias, and per-field attnames like `author_id` are added by the
model metaclass at runtime; ty synthesizes them from the model's field list:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    editor = models.ForeignKey(Author, on_delete=models.CASCADE, null=True)

author = Author.objects.get(pk=1)
reveal_type(author.pk)  # revealed: int
reveal_type(author.id)  # revealed: int

book = Book.objects.get(pk=1)
reveal_type(book.author_id)  # revealed: int
reveal_type(book.editor_id)  # revealed: int | None
```

### Automatic primary key

Django adds an integer `id` field when no primary key is declared. The `pk` attribute is an alias
for the primary key.

```py
from django.db import models

class Book(models.Model):
    title = models.CharField()

def _(book: Book):
    reveal_type(book.id)  # revealed: int
    reveal_type(book.pk)  # revealed: int
```

A subclass inherits the primary key behavior of its parent.

```py
class Ebook(Book):
    pass

def _(ebook: Ebook):
    reveal_type(ebook.id)  # revealed: int
```

### Custom primary key

An explicit primary key determines the type of `pk` and prevents Django from adding `id`.

```py
from django.db import models

class Book(models.Model):
    isbn = models.CharField(max_length=13, primary_key=True)

def _(book: Book):
    reveal_type(book.isbn)  # revealed: str
    reveal_type(book.pk)  # revealed: str

    # This is an error now, `id` is not created when a custom primary key is defined.
    book.id  # error: [unresolved-attribute]
```

Subclassing a model with a custom primary key inherits the primary key behavior and does not
introduce an automatic `id` field.

```py
class Ebook(Book):
    pass

def _(ebook: Ebook):
    reveal_type(ebook.isbn)  # revealed: str
    ebook.id  # error: [unresolved-attribute]
```

An instance read back from a queryset is no different, and the diagnostic names the model:

```py
class Sku(models.Model):
    code = models.CharField(max_length=10, primary_key=True)

sku = Sku.objects.get(pk="x")
reveal_type(sku.pk)  # revealed: str

# error: [unresolved-attribute] "Object of type `Sku` has no attribute `id`"
sku.id
```

### Explicit `id` field

An explicitly declared `id` keeps its field type:

```py
from django.db import models

class Book(models.Model):
    id = models.CharField(max_length=13, primary_key=True)

class Ebook(Book):
    pass

def _(book: Book, ebook: Ebook):
    reveal_type(book.id)  # revealed: str
    reveal_type(ebook.id)  # revealed: str
```

## Foreign key IDs

### Automatic primary key

A `ForeignKey` field `author` can be used to access the referenced `Author` instance via `.author`.
It also creates an `.author_id` attribute which contains that instance's primary-key value:

```py
from django.db import models

class Author(models.Model):
    pass

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    editor = models.ForeignKey(Author, on_delete=models.SET_NULL, null=True, related_name="edited_books")

def _(book: Book):
    reveal_type(book.author)  # revealed: Author
    reveal_type(book.author_id)  # revealed: int

    reveal_type(book.editor)  # revealed: Author | None
    reveal_type(book.editor_id)  # revealed: int | None
```

A `ForeignKey` adds a reverse accessor to the related model. By default, its name is the lowercase
source model name followed by `_set`. The `related_name` parameter overrides this name:

```py
def _(author: Author):
    reveal_type(author.book_set.all())  # revealed: QuerySet[Book, Book]
    reveal_type(author.edited_books.all())  # revealed: QuerySet[Book, Book]
```

Setting `related_name="+"` disables the reverse accessor:

```py
class Review(models.Model):
    reviewer = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="+")

def _(author: Author):
    author.review_set  # error: [unresolved-attribute]
```

### Custom primary key

The type of `<field>_id` follows the related model's primary key, which need not be an integer:

```py
from django.db import models

class Book(models.Model):
    isbn = models.CharField(max_length=13, primary_key=True)

class Review(models.Model):
    book = models.ForeignKey(Book, on_delete=models.CASCADE)

def _(review: Review):
    reveal_type(review.book)  # revealed: Book

    reveal_type(review.book_id)  # revealed: str
```

### Explicit target field

With `to_field`, `<field>_id` contains the value of that field instead of the primary key. In the
following example, the foreign key refers to the `isbn` field, not to `Book`'s primary key (`id`):

```py
from django.db import models

class Book(models.Model):
    id = models.IntegerField(primary_key=True)
    isbn = models.CharField(max_length=13, unique=True)

class Review(models.Model):
    book = models.ForeignKey(Book, to_field="isbn", on_delete=models.CASCADE)

def _(review: Review):
    reveal_type(review.book)  # revealed: Book

    reveal_type(review.book_id)  # revealed: str
```

## Constructor

The stubs declare `Model.__init__` as `(*args: Any, **kwargs: Any)`; ty synthesizes a precise
keyword-only signature from the field list instead. Every parameter is optional — requiredness is a
`full_clean`/`save` concern — and the `pk` alias and fk attnames are accepted alongside the field
names. Many-to-many values cannot be passed at construction.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    birthday = models.DateField(null=True)

class Book(models.Model):
    title = models.TextField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    contributors = models.ManyToManyField(Author)

# revealed: (self: Author, *, name: str | int | Combinable = ..., birthday: str | date | Combinable | None = ..., pk: int | None = ...) -> None
reveal_type(Author.__init__)

author = Author(name="x")
reveal_type(author)  # revealed: Author

book = Book(title="t", author=author, author_id=1)

# error: [unknown-argument] "Argument `nom` does not match any known parameter"
Author(nom="typo")

# error: [unknown-argument] "Argument `contributors` does not match any known parameter"
Book(contributors=[author])
```

## Field names

The `name` parameter overrides the name of the attribute. Django installs the field under that name,
and its constructor and lookups use it:

```py
from django.db import models

class Article(models.Model):
    views = models.IntegerField(name="view_count")

article = Article(view_count=1)

reveal_type(article.view_count)  # revealed: int

# The original field name is not available as an attribute.
# TODO: Should be an unresolved-attribute error.
article.views

# This is correct:
Article(view_count=1)

# Using the original attribute name is incorrect.
Article(views=1)  # error: [unknown-argument]
```

## Reverse accessors

`author.book_set` is defined by `Book`, not `Author`: ty synthesizes reverse accessors from the
to-one relation fields of models in the *same module* (the standard `models.py` layout).
Cross-module relations degrade to unresolved attributes.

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
# error: [unresolved-attribute]
author.proofreader_set
```

## Reverse accessors of inherited relations

A relation an abstract model declares belongs to each concrete model inheriting it, and a
`Meta.default_related_name` names the accessor of every relation that gives no `related_name`. A
model inheriting from a concrete model gets a one-to-one link to it, so the parent has an accessor
named after the child.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Stamped(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta:
        abstract = True

class Post(Stamped):
    pass

class Note(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta:
        default_related_name = "notes"

class Place(models.Model):
    name = models.CharField(max_length=100)

class Restaurant(Place):
    seats = models.IntegerField()

author = Author.objects.get(pk=1)
reveal_type(author.post_set)  # revealed: RelatedManager[Post]
reveal_type(author.notes)  # revealed: RelatedManager[Note]
reveal_type(Place.objects.get(pk=1).restaurant)  # revealed: Restaurant

# error: [unresolved-attribute]
author.stamped_set

# error: [unresolved-attribute]
author.note_set
```

## Lookup, create, and field-name validation

The queryset API accepts `**kwargs` in the stubs; ty validates lookup keys, `create()` keywords, and
literal field-name arguments against the model's fields — the plugin's biggest module, re-derived
statically. Unknown lookups, relations to unresolved models, and non-literal keys are skipped rather
than risk a false positive.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

# valid lookups
Author.objects.filter(name="x")
Author.objects.filter(name__startswith="x")
Author.objects.filter(age__gt=3)
Author.objects.filter(pk=1)
Author.objects.filter(name__isnull=True)
Author.objects.filter(name=None)
Book.objects.filter(author__name="x")
Book.objects.filter(author__isnull=True)
Author.objects.create(name="x", age=3)
Author.objects.order_by("name", "-age")
Book.objects.order_by("author__name")
Author.objects.values("name")

# error: [invalid-field-lookup] "Model `Author` has no field `nam`"
Author.objects.filter(nam="x")

# error: [invalid-field-lookup] "Value for `name__startswith` has type `Literal[1]`, but `Author` expects `str | None`"
Author.objects.filter(name__startswith=1)

# error: [invalid-field-lookup] "Model `Author` has no field `nom`"
Author.objects.create(nom="typo")

# error: [invalid-field-lookup] "Model `Author` has no field `bogus`"
Author.objects.order_by("bogus")

# error: [invalid-field-lookup] "Model `Author` has no field `nonfield` (in lookup `author__nonfield`)"
Book.objects.filter(author__nonfield="x")
```

## The `*_or_create` family's own keywords

`defaults` and `create_defaults` carry the values to apply on create; they are django's own
keywords, not lookups, so they name no field and are not resolved as one.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()

Author.objects.get_or_create(name="x", defaults={"age": 3})
Author.objects.update_or_create(name="x", defaults={"age": 3})
Author.objects.update_or_create(name="x", create_defaults={"age": 3}, defaults={})

async def create_one() -> None:
    await Author.objects.aget_or_create(name="x", defaults={"age": 3})

# the lookup keys beside them are still checked
# error: [invalid-field-lookup] "Model `Author` has no field `nam`"
Author.objects.get_or_create(nam="x", defaults={"age": 3})

# and `defaults` is not a keyword of the plain lookup methods
# error: [invalid-field-lookup] "Model `Author` has no field `defaults`"
Author.objects.filter(defaults={"age": 3})
```

## Reverse relations in lookups

A lookup can span a relation from its other end: django finds the relations other models declare to
a model under each relation's *query name*, which is not the name of its reverse accessor. ty
resolves the relations declared in the model's own module, as it does for reverse accessors.

### The default query name

Without a `related_name`, the query name is the declaring model's name in lower case: `book`, where
the accessor is `book_set`. The lookup continues on the declaring model, so a typo after the
relation is reported against that model.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

Author.objects.filter(book__title="x")  # no diagnostic
Author.objects.filter(book=1)  # no diagnostic
Author.objects.filter(book__isnull=True)  # no diagnostic
Author.objects.exclude(book__author__name="x")  # no diagnostic
Author.objects.order_by("book__title")  # no diagnostic

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in lookup `book__titel`)"
Author.objects.filter(book__titel="x")

# the accessor's name is not a query name
# error: [invalid-field-lookup] "Model `Author` has no field `book_set` (in lookup `book_set__title`)"
Author.objects.filter(book_set__title="x")

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Author.objects.order_by("book__titel")
```

### `related_name` and `related_query_name`

A `related_name` names the accessor and the query name both; a `related_query_name` replaces the
query name alone. A related name ending in `+` hides the accessor, but a `related_query_name` beside
it still names the relation in lookups.

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=100)

class Item(models.Model):
    name = models.CharField(max_length=100)
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="items")
    spare = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="spares", related_query_name="spare")
    hidden = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="+", related_query_name="hidden_item")

Shelf.objects.filter(items__name="x")  # no diagnostic
Shelf.objects.filter(spare__name="x")  # no diagnostic
Shelf.objects.filter(hidden_item__name="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Item` has no field `nme` (in lookup `items__nme`)"
Shelf.objects.filter(items__nme="x")

# error: [invalid-field-lookup] "Model `Shelf` has no field `spares` (in lookup `spares__name`)"
Shelf.objects.filter(spares__name="x")

# error: [invalid-field-lookup] "Model `Shelf` has no field `item` (in lookup `item__name`)"
Shelf.objects.filter(item__name="x")
```

### Related names given positionally

The arguments are bound to the parameters of the field's constructor, so a related name is read
wherever the constructor takes it.

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=100)

class Item(models.Model):
    name = models.CharField(max_length=100)
    shelf = models.ForeignKey(Shelf, models.CASCADE, "items")
    spare = models.OneToOneField(Shelf, models.CASCADE, "id", related_name="spare")

Shelf.objects.filter(items__name="x")  # no diagnostic
Shelf.objects.filter(spare__name="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Shelf` has no field `item` (in lookup `item__name`)"
Shelf.objects.filter(item__name="x")
```

A `ForeignObject` takes its related name after the fields it joins on.

```py
class Label(models.Model):
    shelf_ref = models.IntegerField()
    shelf = models.ForeignObject(Shelf, models.CASCADE, ["shelf_ref"], ["id"], None, "labels")

Shelf.objects.filter(labels__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Shelf` has no field `label` (in lookup `label__id`)"
Shelf.objects.filter(label__id=1)
```

### A related name a splat may give

A dictionary splatted into the call may hold a related name, so no name a lookup spans the relation
by is reported on the model it points at. The model is still read from the call, and lookups on
other models are checked as before.

```py
from typing import Any
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Shelf(models.Model):
    name = models.CharField(max_length=100)

OPTIONS: dict[str, Any] = {"related_name": "items"}

class Item(models.Model):
    shelf = models.ForeignKey(Shelf, models.CASCADE, **OPTIONS)

Shelf.objects.filter(items__id=1)  # no diagnostic
Shelf.objects.filter(entries__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `item` (in lookup `item__id`)"
Author.objects.filter(item__id=1)
```

### A field class that inherits django's constructor

A subclass of a relation field that defines no constructor of its own binds its arguments as
django's does.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Owner[S, G](models.ForeignKey[S, G]):
    pass

class Essay(models.Model):
    title = models.CharField(max_length=100)
    author = Owner(Author, models.CASCADE, "essays")

Author.objects.filter(essays__title="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `essay` (in lookup `essay__title`)"
Author.objects.filter(essay__title="x")
```

### A field class with a constructor of its own

A field class that defines its own constructor decides which of its arguments reach django's
`related_name`, so the relation's name can't be read from the call, and no name a lookup spans it by
is reported on the model it points at.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class OwnedBy[S, G](models.ForeignKey[S, G]):
    def __init__(self, to, related_name, **kwargs):
        kwargs["on_delete"] = models.CASCADE
        super().__init__(to, related_name=related_name, **kwargs)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = OwnedBy(Author, "writings")

Author.objects.filter(writings__title="x")  # no diagnostic
Author.objects.filter(book__title="x")  # no diagnostic
```

Where the model it points at can't be read either, the relation may point at any model of its
module, so no name a lookup spans is reported on any of them.

```py
from typing import Any

class Publisher(models.Model):
    name = models.CharField(max_length=100)

class Owner(models.ForeignKey[Any, Any]):
    def __init__(self, *args, **kwargs):
        kwargs.setdefault("on_delete", models.CASCADE)
        super().__init__(*args, **kwargs)

class Magazine(models.Model):
    publisher = Owner(Publisher, related_name="magazines")

Publisher.objects.filter(magazines__id=1)  # no diagnostic
Author.objects.filter(magazine__id=1)  # no diagnostic
```

### Many-to-many and one-to-one relations

```py
from django.db import models

class Tag(models.Model):
    label = models.CharField(max_length=100)

class Article(models.Model):
    title = models.CharField(max_length=100)
    tags = models.ManyToManyField(Tag, related_name="articles")

class Profile(models.Model):
    tag = models.OneToOneField(Tag, on_delete=models.CASCADE)
    bio = models.CharField(max_length=100)

Tag.objects.filter(articles__title="x")  # no diagnostic
Tag.objects.filter(profile__bio="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Article` has no field `titel` (in lookup `articles__titel`)"
Tag.objects.filter(articles__titel="x")
```

### `Meta.default_related_name` and `%(class)s`

A model's `Meta.default_related_name` is the related name of each of its relations that gives none.
django formats a related name with the declaring model's names, so `%(class)s` reads as the model's
name in lower case. A relation an abstract model declares belongs to each concrete model inheriting
it.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Note(models.Model):
    text = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta:
        default_related_name = "%(class)s_entries"

class Stamped(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(class)s_stamps")

    class Meta:
        abstract = True

class Post(Stamped):
    body = models.CharField(max_length=100)

Author.objects.filter(note_entries__text="x")  # no diagnostic
Author.objects.filter(post_stamps__body="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `note` (in lookup `note__text`)"
Author.objects.filter(note__text="x")

# the abstract model declares no relation of its own
# error: [invalid-field-lookup] "Model `Author` has no field `stamped_stamps` (in lookup `stamped_stamps__body`)"
Author.objects.filter(stamped_stamps__body="x")
```

### A related name with the app label

`%(app_label)s` comes from the app registry, so a name with it is matched against every label: a
segment it could spell is not reported, and nothing is said about what follows it.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Comment(models.Model):
    text = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(app_label)s_%(class)s_set")

Author.objects.filter(blog_comment_set__text="x")  # no diagnostic
Author.objects.filter(blog_comment_set__txet="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `comment_set` (in lookup `comment_set__text`)"
Author.objects.filter(comment_set__text="x")
```

### Multi-table inheritance

A model inheriting from a concrete model is linked to it by a one-to-one field django adds, whose
query name is the child's name. A child's lookups also span the relations declared to its parent,
except the parent's links to its children.

```py
from django.db import models

class Place(models.Model):
    name = models.CharField(max_length=100)

class Restaurant(Place):
    seats = models.IntegerField()

class Review(models.Model):
    place = models.ForeignKey(Place, on_delete=models.CASCADE)

Place.objects.filter(restaurant__seats=1)  # no diagnostic
Restaurant.objects.filter(review__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Restaurant` has no field `sets` (in lookup `restaurant__sets`)"
Place.objects.filter(restaurant__sets=1)
```

The link is a field of the child's, named after the parent, with the `_id` attribute every
one-to-one field has.

```py
restaurant = Restaurant.objects.get(pk=1)
reveal_type(restaurant.place_ptr)  # revealed: Place
reveal_type(restaurant.place_ptr_id)  # revealed: int
Restaurant.objects.filter(place_ptr__name="x")  # no diagnostic
Restaurant.objects.values("place_ptr")  # no diagnostic
Restaurant(place_ptr_id=1, seats=4)  # no diagnostic

# error: [invalid-field-lookup] "Model `Place` has no field `nme` (in lookup `place_ptr__nme`)"
Restaurant.objects.filter(place_ptr__nme="x")
```

django leaves a parent's links out of the relations its children inherit from it, so a child spans
neither its own link nor its siblings' — whether django adds the link or the child declares it with
`parent_link=True` — and a grandchild spans neither its parent's link nor its grandparent's.

```py
class Bar(Place):
    taps = models.IntegerField()

class Cafe(Place):
    place = models.OneToOneField(Place, on_delete=models.CASCADE, parent_link=True, related_name="cafe_link")

class Pizzeria(Restaurant):
    ovens = models.IntegerField()

Place.objects.filter(bar__taps=1)  # no diagnostic
Place.objects.filter(cafe_link__id=1)  # no diagnostic
Restaurant.objects.filter(pizzeria__ovens=1)  # no diagnostic
Pizzeria.objects.filter(review__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Restaurant` has no field `bar` (in lookup `bar__taps`)"
Restaurant.objects.filter(bar__taps=1)

# error: [invalid-field-lookup] "Model `Restaurant` has no field `cafe_link` (in lookup `cafe_link__id`)"
Restaurant.objects.filter(cafe_link__id=1)

# error: [invalid-field-lookup] "Model `Restaurant` has no field `restaurant` (in lookup `restaurant__seats`)"
Restaurant.objects.filter(restaurant__seats=1)

# error: [invalid-field-lookup] "Model `Pizzeria` has no field `restaurant` (in lookup `restaurant__seats`)"
Pizzeria.objects.filter(restaurant__seats=1)

# error: [invalid-field-lookup] "Model `Pizzeria` has no field `pizzeria` (in lookup `pizzeria__ovens`)"
Pizzeria.objects.filter(pizzeria__ovens=1)
```

A grandchild has its own link to its parent, and the link its parent has to the grandparent. A child
that declares its link has no other.

```py
reveal_type(Pizzeria.objects.get(pk=1).restaurant_ptr)  # revealed: Restaurant
reveal_type(Pizzeria.objects.get(pk=1).place_ptr_id)  # revealed: int
Pizzeria.objects.filter(place_ptr__name="x")  # no diagnostic
Cafe.objects.filter(place__name="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Cafe` has no field `place_ptr` (in lookup `place_ptr__id`)"
Cafe.objects.filter(place_ptr__id=1)
```

A link whose `parent_link` can't be read may be either, so a child reports neither its name nor that
of the link django would add in its place.

```py
def is_link() -> bool:
    return True

class Diner(Place):
    place = models.OneToOneField(Place, on_delete=models.CASCADE, parent_link=is_link(), related_name="diner_link")

Restaurant.objects.filter(diner_link__id=1)  # no diagnostic
Diner.objects.filter(place_ptr__id=1)  # no diagnostic
```

A link whose `to` is a string may point at any model, so here too a child reports neither its name
nor that of the link django would add in its place.

```py
class Bistro(Place):
    place = models.OneToOneField("Place", on_delete=models.CASCADE, parent_link=True, related_name="bistro_link")

Bistro.objects.filter(place_ptr__id=1)  # no diagnostic
```

django adds the link only where the child has no attribute of its name, whether the child's own body
binds it or a class it inherits from does. A child that has one has no link, nor the link's `_id`
attribute, and the parent has no relation back to it.

```py
class Tavern(Place):
    def place_ptr(self) -> int:
        return 1

class Linkless:
    place_ptr = None

class Inn(Place, Linkless):
    pass

# error: [unresolved-attribute] "Object of type `Tavern` has no attribute `place_ptr_id`"
Tavern().place_ptr_id

# error: [unknown-argument] "Argument `place_ptr_id` does not match any known parameter"
Inn(place_ptr_id=1)

# error: [invalid-field-lookup] "Model `Inn` has no field `place_ptr`"
Inn.objects.filter(place_ptr=1)

# error: [invalid-field-lookup] "Model `Place` has no field `tavern` (in lookup `tavern__id`)"
Place.objects.filter(tavern__id=1)
```

A proxy model shares its parent's table, so django adds no link for it, and its lookups are those of
the concrete model it stands for, that model's links to its children included.

```py
class CheapPlace(Place):
    class Meta:
        proxy = True

CheapPlace.objects.filter(restaurant__seats=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Place` has no field `cheapplace` (in lookup `cheapplace__name`)"
Place.objects.filter(cheapplace__name="x")

# error: [invalid-field-lookup] "Model `CheapPlace` has no field `place_ptr` (in lookup `place_ptr__id`)"
CheapPlace.objects.filter(place_ptr__id=1)
```

### A concrete parent beside an abstract one

django copies the fields of each abstract model a model inherits from directly, whichever of its
bases comes first, so the relations an abstract base declares are the child's own beside a concrete
parent too.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Place(models.Model):
    name = models.CharField(max_length=100)

class Owned(models.Model):
    owner = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(class)s_owned")

    class Meta:
        abstract = True

class Shop(Place, Owned):
    pass

reveal_type(Author.objects.get(pk=1).shop_owned)  # revealed: RelatedManager[Shop]
Author.objects.filter(shop_owned__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `place_owned` (in lookup `place_owned__id`)"
Author.objects.filter(place_owned__id=1)
```

django does not copy a field that a class before the abstract model in the child's mro already has:
a concrete parent among its own fields, any other class among its attributes. A child that inherits
the abstract model through a concrete parent first has the parent's field rather than a copy, so the
relation is the parent's alone.

```py
class Store(Owned):
    pass

class Outlet(Store, Owned):
    pass

class Ownerless:
    owner = None

class Kiosk(Ownerless, Owned):
    pass

Author.objects.filter(store_owned__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `outlet_owned` (in lookup `outlet_owned__id`)"
Author.objects.filter(outlet_owned__id=1)

# error: [invalid-field-lookup] "Model `Author` has no field `kiosk_owned` (in lookup `kiosk_owned__id`)"
Author.objects.filter(kiosk_owned__id=1)
```

A non-field attribute of a concrete parent does not count: django only looks at a concrete parent's
fields.

```py
class Venue(models.Model):
    owner = None

class Stall(Venue, Owned):
    pass

Author.objects.filter(stall_owned__id=1)  # no diagnostic
```

### An abstract model inheriting a concrete one

django links an abstract model to the concrete models it inherits from directly as it links a
concrete one, and the models inheriting from it copy the link with its other fields. Each has the
link as its own, so the parent has a relation back to each of them.

```py
from django.db import models

class Place(models.Model):
    name = models.CharField(max_length=100)

class Branded(Place):
    brand = models.CharField(max_length=100)

    class Meta:
        abstract = True

class Hotel(Branded):
    pass

class Hostel(Branded):
    pass

reveal_type(Hotel.objects.get(pk=1).place_ptr)  # revealed: Place
reveal_type(Hotel.objects.get(pk=1).place_ptr_id)  # revealed: int
Hotel(place_ptr_id=1, brand="x")  # no diagnostic
Hotel.objects.filter(place_ptr__name="x")  # no diagnostic
Place.objects.filter(hotel__brand="x", hostel__brand="x")  # no diagnostic

# error: [unresolved-attribute] "Object of type `Hotel` has no attribute `branded_ptr_id`"
Hotel.objects.get(pk=1).branded_ptr_id

# error: [invalid-field-lookup] "Model `Place` has no field `branded` (in lookup `branded__id`)"
Place.objects.filter(branded__id=1)

# error: [invalid-field-lookup] "Model `Hostel` has no field `hotel` (in lookup `hotel__id`)"
Hostel.objects.filter(hotel__id=1)
```

### A relation to a proxy model

django registers a relation on the concrete model of the one it points at, and adds its accessor
there, so a relation to a proxy model is spanned from the model the proxy stands for and from each
of its proxies.

```py
from django.db import models

class Place(models.Model):
    name = models.CharField(max_length=100)

class CheapPlace(Place):
    class Meta:
        proxy = True

class FancyPlace(Place):
    class Meta:
        proxy = True

class Voucher(models.Model):
    code = models.CharField(max_length=100)
    place = models.ForeignKey(CheapPlace, on_delete=models.CASCADE)

Place.objects.filter(voucher__code="x")  # no diagnostic
CheapPlace.objects.filter(voucher__code="x")  # no diagnostic
FancyPlace.objects.filter(voucher__code="x")  # no diagnostic

reveal_type(Place.objects.get(pk=1).voucher_set)  # revealed: RelatedManager[Voucher]
reveal_type(FancyPlace.objects.get(pk=1).voucher_set)  # revealed: RelatedManager[Voucher]

# error: [invalid-field-lookup] "Model `Voucher` has no field `cod` (in lookup `voucher__cod`)"
Place.objects.filter(voucher__cod="x")
```

### Generic relations

A `GenericRelation` is spanned from the model it points at only under its `related_query_name`:
without one, django hides the relation.

```py
from django.contrib.contenttypes.fields import GenericForeignKey, GenericRelation
from django.contrib.contenttypes.models import ContentType
from django.db import models

class TaggedItem(models.Model):
    tag = models.CharField(max_length=100)
    content_type = models.ForeignKey(ContentType, on_delete=models.CASCADE, related_name="+")
    object_id = models.PositiveIntegerField()
    content_object = GenericForeignKey("content_type", "object_id")

class Bookmark(models.Model):
    url = models.CharField(max_length=100)
    tags = GenericRelation(TaggedItem, related_query_name="bookmark")

class Note(models.Model):
    text = models.CharField(max_length=100)
    tags = GenericRelation(TaggedItem)

TaggedItem.objects.filter(bookmark__url="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Bookmark` has no field `ulr` (in lookup `bookmark__ulr`)"
TaggedItem.objects.filter(bookmark__ulr="x")

# error: [invalid-field-lookup] "Model `TaggedItem` has no field `note` (in lookup `note__text`)"
TaggedItem.objects.filter(note__text="x")
```

### A `ForeignObject`

A `ForeignObject` names its target with its `to` argument, and is spanned from there as a foreign
key is.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Entry(models.Model):
    author_ref = models.IntegerField()
    author = models.ForeignObject(Author, on_delete=models.CASCADE, from_fields=["author_ref"], to_fields=["id"])

Author.objects.filter(entry__author_ref=1)  # no diagnostic
reveal_type(Author.objects.get(pk=1).entry_set)  # revealed: RelatedManager[Entry]

# error: [invalid-field-lookup] "Model `Entry` has no field `author_rf` (in lookup `entry__author_rf`)"
Author.objects.filter(entry__author_rf=1)
```

### A `Meta` that inherits `abstract`

django reads `abstract` off a model's `Meta` as an attribute, through that `Meta`'s own bases. Once
it has made an abstract model, it sets `abstract = False` on the `Meta` it took from that model, so
the documented idiom of a child's `Meta` inheriting its abstract parent's makes a concrete model,
and the relations it declares are its own.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Base(models.Model):
    class Meta:
        abstract = True

class Child(Base):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta(Base.Meta):
        ordering = ["id"]

Author.objects.filter(child__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `chld` (in lookup `chld__id`)"
Author.objects.filter(chld__id=1)
```

A `Meta` that is not one a model's body defines may have been bound as the `Meta` of an abstract
model elsewhere, and reset there, so an `abstract = True` read from it may no longer hold. A model
whose `Meta` inherits one, or is one, may be concrete, and the relations it declares are not
reported.

```py
class AbstractMeta:
    abstract = True

class Draft(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta(AbstractMeta):
        pass

class Shared(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    Meta = AbstractMeta

class Final(Draft):
    pass

Author.objects.filter(final__id=1)  # no diagnostic
Author.objects.filter(draft__id=1)  # no diagnostic
Author.objects.filter(shared__id=1)  # no diagnostic
```

A model whose abstractness can't be told may declare its relations or not, so their names are not
reported on the models they point at. On any other model they are.

```py
def is_abstract() -> bool:
    return True

class Undecided(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta:
        abstract = is_abstract()

Author.objects.filter(undecided__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Child` has no field `undecided` (in lookup `undecided__id`)"
Child.objects.filter(undecided__id=1)
```

A model with no `Meta` of its own takes its options from the `Meta` it inherits, `abstract` among
them. `ModelBase` registers such a model, popping no `Meta` from it, but where the inherited `Meta`
says abstract, the model is abstract to the models inheriting from it, and declares no relations.
Here that `Meta` is one a class that is not a model keeps, so whether it says abstract can't be
told.

```py
class Mixin:
    class Meta:
        abstract = True

class Entry(Mixin, models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

class Post(Entry):
    class Meta:
        pass

Author.objects.filter(post__id=1)  # no diagnostic
Author.objects.filter(entry__id=1)  # no diagnostic
```

A base of a `Meta` that defines `__init_subclass__` runs code of its own as the `Meta` is made,
which may set `abstract` on it, so what that `Meta` says can't be told.

```py
class AbstractByDefault:
    def __init_subclass__(cls, **kwargs):
        super().__init_subclass__(**kwargs)
        cls.abstract = True

class Owned(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(class)s_items")

    class Meta(AbstractByDefault):
        pass

class Book(Owned):
    pass

Author.objects.filter(book_items__id=1)  # no diagnostic
Owned.Meta  # no diagnostic
```

### A model inheriting one whose abstractness can't be told

The relations a model's own body declares are its own whatever its bases are, so they have their
accessors and query names even where a model it inherits from may be abstract or concrete.

```py
from django.db import models

def is_abstract() -> bool:
    return True

class Team(models.Model):
    name = models.CharField(max_length=100)

class Base(models.Model):
    class Meta:
        abstract = is_abstract()

class Thing(Base):
    team = models.ForeignKey(Team, on_delete=models.CASCADE)

def _(team: Team):
    reveal_type(team.thing_set)  # revealed: RelatedManager[Thing]

Team.objects.filter(thing__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Team` has no field `thng` (in lookup `thng__id`)"
Team.objects.filter(thng__id=1)
```

django links an abstract model to its concrete parents as it does a concrete one, so a model whose
abstractness can't be told has its links all the same. A model inheriting it may be linked to it,
where it is concrete, so the name of that link is not reported, but django names a link after a
model's concrete model, so no link is ever named after a proxy model it inherits from.

```py
class Site(models.Model):
    name = models.CharField(max_length=100)

class SiteProxy(Site):
    class Meta:
        proxy = True

class Undecided(SiteProxy):
    class Meta:
        abstract = is_abstract()

class Campus(Undecided):
    pass

reveal_type(Undecided().site_ptr_id)  # revealed: int
reveal_type(Campus().site_ptr_id)  # revealed: int
Campus().undecided_ptr_id  # no diagnostic

# error: [unresolved-attribute] "Object of type `Campus` has no attribute `siteproxy_ptr_id`"
Campus().siteproxy_ptr_id
```

### A model whose abstractness depends on itself

A model whose abstractness depends on itself, through a relation django registers only where the
model is concrete, has an answer that keeps changing as it is worked out, so it can't be told: the
model may keep its `Meta`, and its relation may be registered, so the relation's query name is not
reported, though a name no relation has still is. One whose answer settles has that answer.

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=100)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.member_set is not None

class Guest(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.guest_set is None

def _():
    Member.Meta  # no diagnostic
    Club.objects.filter(member__id=1, guest__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `membr` (in lookup `membr__id`)"
    Club.objects.filter(membr__id=1)

    # error: [unresolved-attribute] "Class `Guest` has no attribute `Meta`"
    Guest.Meta
```

### A self-dependent abstractness read at module level

Read first at module level rather than in a function, the answer is the same. Since whether `Club`
has the accessor is what can't be told, the accessor reads as `Unknown` too.

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=100)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.member_set is not None

Club.objects.filter(member__id=1)  # no diagnostic
reveal_type(Club().member_set)  # revealed: RelatedManager[Member] | Unknown
```

### A self-dependent abstractness after a module-level call

Whether the classes after a call at module level are made at all depends on whether the call
returns, which depends on the relations of the module when the call reads a model's attribute.

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=100)

Club.objects.filter(name="x")  # no diagnostic

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.member_set is not None

Club.objects.filter(member__id=1)  # no diagnostic
```

### A self-dependent abstractness beside other models

A call at module level makes whether the classes after it are reached part of the cycle, which then
takes in the models before them as well: here one of unknown abstractness and a proxy model.

```py
from django.db import models

def is_abstract() -> bool:
    return True

class Team(models.Model):
    name = models.CharField(max_length=100)

    class Meta:
        abstract = is_abstract()

Team.objects.filter(name="x")  # no diagnostic

class Site(models.Model):
    class Meta:
        proxy = True

class Club(models.Model):
    name = models.CharField(max_length=100)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.member_set is not None

Club.objects.filter(member__id=1)  # no diagnostic
```

### Models whose abstractness depends on each other

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=100)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.guest_set is not None

class Guest(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.member_set is not None

Club.objects.filter(member__id=1, guest__id=1)  # no diagnostic
```

### A model whose abstractness depends on its parent link

The link multi-table inheritance adds is a relation like any other.

```py
from django.db import models

class Place(models.Model):
    name = models.CharField(max_length=100)

class Restaurant(Place):
    class Meta:
        abstract = Place.restaurant is not None

Place.objects.filter(restaurant__id=1)  # no diagnostic
```

### A model whose `Meta` depends on its own relation

Whether the model keeps a `Meta` at all can depend on the relation too.

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=100)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = True

    if Club.member_set is None:
        del Meta

Club.objects.filter(member__id=1)  # no diagnostic
```

### A custom user model

django-stubs declare the `abstract` of `AbstractUser`'s `Meta` with no value, which says nothing of
what it is, so it is read from django's own `AbstractUser`, whose `Meta` says `abstract = True`. A
user model inheriting it is concrete, with a `Meta` of its own or without one: the
`AbstractUser.Meta` it inherits has been reset by django. The relations declared to it, and those it
declares itself, are its own.

```py
from django.contrib.auth.models import AbstractUser
from django.db import models

class Member(AbstractUser):
    nickname = models.CharField(max_length=10)

    class Meta(AbstractUser.Meta):  # no diagnostic
        verbose_name = "member"

class Post(models.Model):
    author = models.ForeignKey(Member, on_delete=models.CASCADE)

def _(member: Member):
    reveal_type(member.post_set)  # revealed: RelatedManager[Post]

Member.objects.filter(post__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Member` has no field `pots` (in lookup `pots__id`)"
Member.objects.filter(pots__id=1)
```

One with no `Meta` of its own is concrete too.

```py
class Guest(AbstractUser):
    pass

class Visit(models.Model):
    guest = models.ForeignKey(Guest, on_delete=models.CASCADE)

Guest.objects.filter(visit__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Guest` has no field `vist` (in lookup `vist__id`)"
Guest.objects.filter(vist__id=1)
```

`AbstractUser` and the models it inherits from, `AbstractBaseUser` and `PermissionsMixin`, are all
abstract, so a user model copies their fields, and multi-table inheritance links it to none of them.

```py
# revealed: (self: Guest, *, is_superuser: bool | Combinable = ..., password: str | int | Combinable = ..., last_login: str | date | Combinable | None = ..., username: str | int | Combinable = ..., first_name: str | int | Combinable = ..., last_name: str | int | Combinable = ..., email: str | Combinable = ..., is_staff: bool | Combinable = ..., is_active: bool | Combinable = ..., date_joined: str | date | Combinable = ..., pk: int | None = ...) -> None
reveal_type(Guest.__init__)

# error: [unresolved-attribute] "Object of type `Guest` has no attribute `abstractuser_ptr`"
Guest().abstractuser_ptr

# error: [unknown-argument] "Argument `abstractbaseuser_ptr_id` does not match any known parameter"
Guest(abstractbaseuser_ptr_id=1)

# error: [invalid-field-lookup] "Model `Guest` has no field `permissionsmixin_ptr`"
Guest.objects.filter(permissionsmixin_ptr=1)
```

### A relation whose target can't be resolved

A relation to a model named by a string may point at any model of its module, so its query name is
not reported there, and neither is anything after it. A relation declared in another module is not
seen at all.

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=100)

class Item(models.Model):
    name = models.CharField(max_length=100)
    shelf = models.ForeignKey("Shelf", on_delete=models.CASCADE, related_name="items")

Shelf.objects.filter(items__name="x")  # no diagnostic
Shelf.objects.filter(items__nme="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Shelf` has no field `itemz` (in lookup `itemz__name`)"
Shelf.objects.filter(itemz__name="x")
```

## A concrete model's `Meta`

django's `ModelBase` takes a model's `Meta` out of the class body and reads the model's options from
it, so a concrete model has no `Meta` attribute of its own, and its `Meta` overrides nothing it
inherits.

```py
from django.db import models

class Stamped(models.Model):
    created = models.DateTimeField(auto_now_add=True)

    class Meta:
        abstract = True
        ordering = ["-created"]

class Shelf(Stamped):
    name = models.CharField(max_length=100)

    class Meta:  # no diagnostic
        ordering = ["name"]

class Place(models.Model):
    class Meta:
        ordering = ["id"]

class Restaurant(Place):
    class Meta:  # no diagnostic
        ordering = ["-id"]
```

A `Meta` inheriting the abstract parent's makes a concrete model too: django has reset that `Meta`'s
`abstract` by then.

```py
class Bin(Stamped):
    class Meta(Stamped.Meta):  # no diagnostic
        ordering = ["-id"]
```

Reading `Meta` off a concrete model finds what its bases leave: an abstract model's `Meta`, whose
`abstract` django has reset, or nothing at all.

```py
reveal_type(Shelf.Meta.abstract)  # revealed: bool

# error: [unresolved-attribute] "Class `Restaurant` has no attribute `Meta`"
Restaurant.Meta

# error: [unresolved-attribute] "Class `Place` has no attribute `Meta`"
Place.Meta
```

An abstract model gets its `Meta` back as an attribute, for the models inheriting from it to inherit
its options from, so a `Meta` there is checked as any nested class replacing an inherited one is.

```py
class Archived(Stamped):
    class Meta:  # error: [invalid-attribute-override]
        abstract = True
```

`ModelBase` pops a `Meta` only from a class with a base that is an instance of `ModelBase` in turn.
Any other class it is the metaclass of, `Model` itself among them, is made as `type` makes any
other.

```py
from django.db.models.base import ModelBase

class Registry(metaclass=ModelBase):
    class Meta:
        app_label = "registry"

reveal_type(Registry.Meta)  # revealed: <class 'Meta'>
```

A class inheriting from such a class has a base that is an instance of `ModelBase`, so its `Meta` is
popped, model or not.

```py
class Root(metaclass=ModelBase):
    pass

class Entry(Root):
    class Meta:
        app_label = "registry"

# error: [unresolved-attribute] "Class `Entry` has no attribute `Meta`"
Entry.Meta
```

A `Meta` whose `abstract` is computed from its other options is read like any other: here it is
false, so django registers the model, checks its `ordering`, and pops its `Meta`.

```py
class Shop(models.Model):
    name = models.CharField(max_length=100)

    class Meta:
        # error: [invalid-field-lookup] "Model `Shop` has no field `nme` (in `ordering`)"
        ordering = ["nme"]
        abstract = ordering is None

# error: [unresolved-attribute] "Class `Shop` has no attribute `Meta`"
Shop.Meta
```

A model whose abstractness can't be told may keep its `Meta`, so that `Meta` is checked too: one
whose `Meta` inherits `abstract = True` from a class that may have been the `Meta` of another
abstract model, and reset there, or one whose `abstract` has no known truth value.

```py
class AbstractMeta:
    abstract = True

class Draft(Stamped):
    class Meta(AbstractMeta):  # error: [invalid-attribute-override]
        ordering = ["created"]

def is_abstract() -> bool:
    return True

class Undecided(Stamped):
    class Meta:  # error: [invalid-attribute-override]
        abstract = is_abstract()
```

## A concrete model's `Meta` in a `.by` file

The models a `.by` file declares are django models too, and `ModelBase` pops their `Meta` just the
same.

```by
from django.db import models

class Base(models.Model):
    class Meta:
        abstract = True

class Lid(Base):
    size = models.IntegerField()

    class Meta:  # no diagnostic
        ordering = ["size"]
```

## Model `Meta.ordering`

`Meta.ordering` holds `order_by` syntax — a leading `-` and the `?` sentinel are both legal. Django
resolves it at import time and reports a bad entry as `models.E015`; the stubs type it as plain
`list[str]`, so ty resolves each literal entry against the model declaring the `Meta`.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    published = models.DateField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta:
        ordering = ["-published", "title", "pk", "?", "author__name", "author_id", "author"]

class Bad(models.Model):
    title = models.CharField(max_length=100)

    class Meta:
        ordering = [
            "title",
            # error: [invalid-field-lookup] "Model `Bad` has no field `nope` (in `ordering`)"
            "nope",
            # error: [invalid-field-lookup] "Model `Bad` has no field `alsonope` (in `ordering`)"
            "-alsonope",
        ]
```

django checks the ordering of the models it registers, which an abstract model is not, so an
abstract model's ordering may name a field only the models inheriting it have.

```py
class Stamped(models.Model):
    class Meta:
        abstract = True
        ordering = ["id"]  # no diagnostic
```

## `Meta.ordering` refusals

Nothing is reported when the list cannot be read exhaustively, when the `Meta` belongs to something
that is not a model, or when `ordering` is written outside a `Meta`.

```py
from django.db import models

NAMES = ["nope"]

class Book(models.Model):
    title = models.CharField(max_length=100)

    class Meta:
        # a name, not a literal list — its elements are unknown here
        ordering = NAMES

class Dynamic(models.Model):
    title = models.CharField(max_length=100)

    class Meta:
        # one non-literal element makes the whole list unverifiable
        ordering = ["nope", *NAMES]

class Annotated(models.Model):
    title = models.CharField(max_length=100)

    class Meta:
        # an annotation changes nothing about the entries
        # error: [invalid-field-lookup] "Model `Annotated` has no field `nope` (in `ordering`)"
        ordering: list[str] = ["title", "nope"]

class NotAMeta(models.Model):
    title = models.CharField(max_length=100)

    class Config:
        ordering = ["nope"]

class Plain:
    class Meta:
        ordering = ["nope"]

class AlsoNotChecked(models.Model):
    title = models.CharField(max_length=100)
    # `ordering` on the model itself is not django's `Meta.ordering`
    ordering = ["nope"]
```

## Choices

### Display methods

The `choices` parameter can be used to map the actual stored values for a field to human-readable
labels. Django adds `get_<field>_display()` methods for fields that have `choices` defined:

```py
from django.db import models

class Article(models.Model):
    status = models.CharField(
        max_length=1,
        choices=[("D", "Draft"), ("P", "Published")],
    )
    visibility = models.CharField(
        name="access",
        max_length=1,
        choices=[("P", "Public"), ("R", "Private")],
    )

article = Article(status="P")

reveal_type(article.status)  # revealed: str
reveal_type(article.get_status_display())  # revealed: str
```

An explicit `name` determines the names of generated methods, overriding the assignment name:

```py
reveal_type(article.get_access_display())  # revealed: str

# A `get_<field>_display()` method for the original field name is not available.
article.get_visibility_display()  # error: [unresolved-attribute]
```

### Fields without choices

A field declared without `choices`, or with `choices=None`, gets no such method:

```py
from django.db import models

class Article(models.Model):
    STATUS = [("d", "Draft"), ("p", "Published")]
    status = models.CharField(max_length=1, choices=STATUS)
    title = models.CharField(max_length=100)
    summary = models.CharField(max_length=100, choices=None)

article = Article.objects.get(pk=1)
reveal_type(article.get_status_display())  # revealed: str

# error: [unresolved-attribute] "Object of type `Article` has no attribute `get_title_display`"
article.get_title_display()

# error: [unresolved-attribute] "Object of type `Article` has no attribute `get_summary_display`"
article.get_summary_display()
```

## Date navigation

Django adds `get_next_by_<field>()` and `get_previous_by_<field>()` methods for date fields that do
not have `null=True`. These methods return the next/previous instance of the corresponding model
when ordered by that specific date field:

```py
from django.db import models

class Article(models.Model):
    published = models.DateField()
    updated = models.DateTimeField()
    reviewed = models.DateField(null=True)

def _(article: Article):
    reveal_type(article.get_next_by_published())  # revealed: Article
    reveal_type(article.get_previous_by_published())  # revealed: Article

    # Date fields with `null=True` do not generate these methods.
    article.get_next_by_reviewed()  # error: [unresolved-attribute]
    article.get_previous_by_reviewed()  # error: [unresolved-attribute]
```

`DateTimeField` also generates these methods:

```py
def _(article: Article):
    reveal_type(article.get_next_by_updated())  # revealed: Article
    reveal_type(article.get_previous_by_updated())  # revealed: Article
```

Keyword arguments filter the candidate instances:

```py
def _(article: Article):
    reveal_type(article.get_next_by_published(published__year=2026))  # revealed: Article
    reveal_type(article.get_previous_by_published(published__year=2026))  # revealed: Article
```

These methods return `Self`, so when invoked on subclasses, we get back instances of the subclass:

```py
class NewsArticle(Article):
    pass

def _(article: NewsArticle):
    reveal_type(article.get_next_by_published())  # revealed: NewsArticle
    reveal_type(article.get_previous_by_published())  # revealed: NewsArticle
    reveal_type(Article.get_next_by_published(article))  # revealed: NewsArticle
    reveal_type(Article.get_previous_by_published(article))  # revealed: NewsArticle
```

## Many-to-many reverse accessors

The reverse side of a `ManyToManyField` is synthesized like a foreign-key reverse accessor, but as a
`ManyRelatedManager`.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    contributors = models.ManyToManyField(Author)
    editors = models.ManyToManyField(Author, related_name="edited_books")

author = Author.objects.get(pk=1)
reveal_type(author.book_set)  # revealed: ManyRelatedManager[Book, Unknown]
reveal_type(author.book_set.all())  # revealed: QuerySet[Book, Book]
reveal_type(author.edited_books)  # revealed: ManyRelatedManager[Book, Unknown]
```

## values() / values_list() row types

The stubs type these as `QuerySet[Model, dict[str, Any]]` / `QuerySet[Model, Any]`; ty refines the
row type from the literal field arguments (a bare relation reads as its target pk, `flat=True`
unwraps a single field). `named=True`, `values_list()` with no fields, and any non-literal field
fall back to the stub type.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

reveal_type(Author.objects.values_list("name", "age"))  # revealed: QuerySet[Author, tuple[str, int]]
reveal_type(Author.objects.values_list("name", flat=True))  # revealed: QuerySet[Author, str]
reveal_type(Author.objects.values("name", "age"))  # revealed: QuerySet[Author, dict[str, str | int]]
reveal_type(Book.objects.values_list("author__name", flat=True))  # revealed: QuerySet[Book, str]
reveal_type(Book.objects.values_list("author", flat=True))  # revealed: QuerySet[Book, int]

# not refined — fall back to the stub row type
reveal_type(Author.objects.values_list("name", named=True))  # revealed: QuerySet[Author, Any]
reveal_type(Author.objects.values_list())  # revealed: QuerySet[Author, Any]
```

## Settings the project's settings module names

`django.conf.settings` answers every attribute through `__getattr__`, so the stubs can only say
`Any`. The project's settings module is ordinary python sitting in the project, and `manage.py` says
which module it is, so a setting the module assigns is read off it.

Only what django itself copies is read: a name is a setting when `name.isupper()`, which is the test
django applies to the module's contents.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.settings")
```

`conf/__init__.py`:

```py
```

`conf/settings.py`:

```py
DEBUG = True
ROOT_URLCONF = "conf.urls"
SESSION_COOKIE_AGE = 1209600
MY_CUSTOM = "anything the project likes"
lowercase = "not a setting"
```

`app.py`:

```py
from django.conf import settings

reveal_type(settings.DEBUG)  # revealed: bool
reveal_type(settings.ROOT_URLCONF)  # revealed: str
reveal_type(settings.SESSION_COOKIE_AGE)  # revealed: int
reveal_type(settings.MY_CUSTOM)  # revealed: str

# nothing names it, so it stays what the stubs say
reveal_type(settings.NOT_A_SETTING_ANYWHERE)  # revealed: Any

# django copies only upper-case names off the module, so this is not a setting
reveal_type(settings.lowercase)  # revealed: Any

# what the stubs declare outright still wins
reveal_type(settings.SETTINGS_MODULE)  # revealed: str
```

## Settings whose value describes only one deployment

A container's inferred element types come from the literal this deployment happens to hold, and
django's contract is that anything may read and write keys the literal never mentions —
`settings.DATABASES[alias]["TEST"]["USER"]` is django's own code. Such a setting keeps the `Any` the
stubs give it rather than a type that is narrower than the setting really is.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.settings")
```

`conf/__init__.py`:

```py
```

`conf/settings.py`:

```py
from pathlib import Path

BASE_DIR = Path(__file__).resolve().parent.parent
DATABASES = {"default": {"ENGINE": "django.db.backends.sqlite3", "NAME": ":memory:"}}
INSTALLED_APPS = ["django.contrib.auth"]
```

`app.py`:

```py
from django.conf import settings

reveal_type(settings.DATABASES)  # revealed: Any
reveal_type(settings.INSTALLED_APPS)  # revealed: Any

# a value whose type carries no arguments has no such gap
reveal_type(settings.BASE_DIR)  # revealed: Path
```

## No settings module named

A project may configure settings programmatically with `settings.configure()`, or run with
`DJANGO_SETTINGS_MODULE` set in its environment and written down nowhere. Nothing in the project
says what the settings are, so every setting stays `Any`.

`app.py`:

```py
from django.conf import settings

settings.configure(DEBUG=True)

reveal_type(settings.DEBUG)  # revealed: Any
```

## A settings module assembled from another

The split-settings layout — a per-environment module that starts `from .base import *` — is read
through the star import, since that is how the names reach the module django imports.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.local")
```

`conf/__init__.py`:

```py
```

`conf/base.py`:

```py
ROOT_URLCONF = "conf.urls"
SECRET_KEY = "shared"
```

`conf/local.py`:

```py
from .base import *

DEBUG = True
```

`app.py`:

```py
from django.conf import settings

reveal_type(settings.DEBUG)  # revealed: bool
reveal_type(settings.ROOT_URLCONF)  # revealed: str
reveal_type(settings.SECRET_KEY)  # revealed: str
```

## Model fields in a `.by` file

A constructor call infers as `final CharField[…]` in basedpython, so everything a model's fields
drive has to read through the use-site modifier to see the class the call constructs.

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

author = Author.objects.get(pk=1)
reveal_type(author.name)  # revealed: str
Author.objects.filter(name="x")

# error: [invalid-field-lookup] "Model `Author` has no field `nam`"
Author.objects.filter(nam="x")
```

## Lookups written as expressions

basedpython spells the `__` lookup DSL as ordinary expressions. A name in the leading position of a
comparison that resolves nowhere in the lexical chain, and names a field of the model the queryset
is over, is a field path — `author.name` traverses the relation exactly as `author__name` does.

```by
from datetime import date
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()

class Book(models.Model):
    title = models.CharField(max_length=100)
    published = models.DateField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

reveal_type(Book.objects.filter(title == "x"))  # revealed: QuerySet[Book, Book]
Book.objects.filter(published > date(1970, 1, 1))
Book.objects.filter(published >= date(1970, 1, 1))
Book.objects.filter(published < date(1970, 1, 1))
Book.objects.filter(published <= date(1970, 1, 1))
Book.objects.filter(title in ["a", "b"])
Book.objects.filter(author.name == "x")
Book.objects.filter(author.age > 3)
Book.objects.filter(pk == 1)
Book.objects.exclude(title == "x")
Book.objects.get(pk == 1)
```

## A lookup path types as the fields it names

The leading name is the field, and a relation traverses into the model it targets, so the segments
after it are ordinary member accesses — including the ones django reads as transforms.

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    published = models.DateField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

Book.objects.filter(author.name == "x")
Book.objects.filter(published.year == 1970)

# a segment after a concrete field is a lookup or a transform, and an unrecognized one is left
# alone rather than reported — exactly as `filter(published__nonmember=1970)` is today, since
# django lets a project register lookups of its own
Book.objects.filter(published.nonmember == 1970)
```

## An unknown segment is reported

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

# error: [invalid-field-lookup] "Model `Author` has no field `nonfield` (in lookup `author__nonfield`)"
Book.objects.filter(author.nonfield == "x")
```

## A reverse relation in a lookup expression

The leading name can be the query name of a relation another model declares, and the segments after
it are member accesses on that model.

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

Author.objects.filter(book.title == "x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in lookup `book__titel`)"
Author.objects.filter(book.titel == "x")
```

## A value the field cannot hold is reported

```by
from django.db import models

class Author(models.Model):
    age = models.IntegerField()

# error: [invalid-field-lookup] "Value for `age__gt` has type `b"x"`, but `Author` expects `int | float | str | Combinable | None`"
Author.objects.filter(age > b"x")
```

## Lexical scope wins

A name bound anywhere in the chain keeps its ordinary meaning, so nothing that resolves today
changes: the comparison is an ordinary `bool` the queryset method takes positionally.

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

def search(name: str) -> None:
    # `name` is the parameter, not the field
    reveal_type(Author.objects.filter(name == "x"))  # revealed: QuerySet[Author, Author]
```

## A builtin is a lexical binding too

`id` names the builtin, so it is never read as the model's primary key. `pk` is the spelling that
resolves.

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

# no lookup here — `id` is the builtin function
Author.objects.filter(id == 1)
Author.objects.filter(pk == 1)
```

## Operators with no lookup spelling

`!=` has no `__` form — django writes it as `.exclude(...)` or `~Q(...)`, both of which change the
method being called — so it stays an ordinary comparison and its name stays unresolved.

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

# error: [unresolved-reference] "Name `name` used when not defined"
Author.objects.filter(name != "x")
```

## Ordinary arguments pass through

```by
from django.db import models
from django.db.models import Q

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()

def build(kwargs: dict[str, str], q: Q) -> None:
    Author.objects.filter(Q(name="a") | Q(name="b"))
    Author.objects.filter(q)
    Author.objects.filter(**kwargs)
    Author.objects.filter(name__startswith="x")
    Author.objects.filter(q, age > 3)
```

## A json key is a subscript

A `JSONField` holds arbitrary json, so its `__` segments are object keys rather than a closed set of
lookups. A subscript spells one: `data["key"]` is `data__key`, and what it reads back is json.

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

Doc.objects.filter(data["key"] == 1)
Doc.objects.filter(data["key"] == "x")
reveal_type(Doc.objects.filter(data["key"] == 1))  # revealed: QuerySet[Doc, Doc]
```

## Json keys nest, and the operators still apply

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

# data__a__b=1
Doc.objects.filter(data["a"]["b"] == 1)
# data__key__gt=1
Doc.objects.filter(data["key"] > 1)
Doc.objects.filter(data["key"] >= 1)
Doc.objects.filter(data["key"] < 1)
Doc.objects.filter(data["key"] <= 1)
Doc.objects.filter(data["key"] in [1, 2])
```

## An integer subscript is a json array index

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

# data__0=1
Doc.objects.filter(data[0] == 1)
# data__0__1=1
Doc.objects.filter(data[0][1] == 1)
# data__a__0__gt=1
Doc.objects.filter(data["a"][0] > 1)
```

## A json key on a relation's field

```by
from django.db import models

class Author(models.Model):
    data = models.JSONField()

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

# author__data__key=1
Book.objects.filter(author.data["key"] == 1)
```

## An arbitrary json key is not an unknown field

Every string is a legal key, so nothing is reported for one — exactly as nothing is reported for the
keyword form's `filter(data__anything=1)`.

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

Doc.objects.filter(data["not_a_field"] == 1)
Doc.objects.filter(data__not_a_field=1)
```

## A subscript on a field with no key transform is left alone

`data["k"]` on a `CharField` is nonsense — django raises `FieldError` for `title__k`. The argument
keeps the meaning it has today, which leaves its leading name unresolved.

```by
from django.db import models

class Book(models.Model):
    title = models.CharField(max_length=100)

# error: [unresolved-reference] "Name `title` used when not defined"
Book.objects.filter(title["k"] == 1)
```

## A subscript on a relation is left alone

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

# error: [unresolved-reference] "Name `author` used when not defined"
Book.objects.filter(author["k"] == 1)
```

## A json key django reads as a lookup is left alone

Django resolves the last segment of a keyword as a lookup when the field has one by that name, so
`data__gt=1` asks for `data > 1` rather than for the key `"gt"`. There is no keyword that spells
that key, so the subscript is refused rather than lowered to a different query.

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

# error: [unresolved-reference] "Name `data` used when not defined"
Doc.objects.filter(data["gt"] == 1)
```

## A json key with no keyword spelling is left alone

Django reads a segment that parses as an integer as an array index, so the string key `"0"` has no
`__` form of its own. Nor does a key that is not spellable inside an identifier, one holding the
`__` separator, or a negative index.

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

def refusals() -> None:
    # error: [unresolved-reference] "Name `data` used when not defined"
    Doc.objects.filter(data["0"] == 1)
    # error: [unresolved-reference] "Name `data` used when not defined"
    Doc.objects.filter(data["a b"] == 1)
    # error: [unresolved-reference] "Name `data` used when not defined"
    Doc.objects.filter(data["a__b"] == 1)
    # error: [unresolved-reference] "Name `data` used when not defined"
    Doc.objects.filter(data[-1] == 1)
```

## A subscript that is not a literal is left alone

A key held in a variable cannot be read here, and a slice is `ArrayField`'s spelling, which a json
field reads as an index.

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

def refusals(key: str) -> None:
    # error: [unresolved-reference] "Name `data` used when not defined"
    Doc.objects.filter(data[key] == 1)
    # error: [unresolved-reference] "Name `data` used when not defined"
    Doc.objects.filter(data[1:2] == 1)
```

## A dot after a json key is left alone

The dotted part of a path names the field; a dot after a subscript names nothing django spells.

```by
from django.db import models

class Doc(models.Model):
    data = models.JSONField()

# error: [unresolved-reference] "Name `data` used when not defined"
Doc.objects.filter(data["a"].b == 1)
```

## A path segment django would read back as two is left alone

Nothing escapes the `__` separator, so a dunder attribute spells more segments than the path has.

```by
from django.db import models

class Book(models.Model):
    published = models.DateField()

# error: [unresolved-reference] "Name `published` used when not defined"
Book.objects.filter(published.__class__ == 1)
```
