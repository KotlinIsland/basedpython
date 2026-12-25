# Django

Types come from the `django-stubs` PEP 561 package. The stubs are designed around their mypy plugin;
these tests record what works plugin-free, and what ty's dedicated django support re-derives (see
`docs/basedpython/frameworks/django.md`).

A model lacks a name only where every module that may declare a relation to it is known, which takes
a settings module whose installed apps can all be read. So the tests that assert a missing attribute
or field install the code they check as an app, with a `manage.py` naming a `settings.py`.

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django==6.1.4", "django-stubs==6.1.3"]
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

reveal_type(Author.objects)  # revealed: Manager[Author, QuerySet[Author, Author]]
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
own manager is not checked against the `objects` manager the stubs give a model.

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

reveal_type(Item.objects)  # revealed: ManagerFromItemQuerySet[Item, ItemQuerySet]
reveal_type(Item.objects.cheap())  # revealed: ItemQuerySet
reveal_type(Item.objects.filter(price=1).cheap())  # revealed: ItemQuerySet
reveal_type(Item.objects.get(pk=1))  # revealed: Item
reveal_type(Item.via_from_queryset.cheap())  # revealed: ItemQuerySet
reveal_type(Item.subclassed.priced(1).cheap())  # revealed: ItemQuerySet

# django marks `QuerySet.delete` `queryset_only = True`
# error: [missing-attribute] "Object of type `ManagerFromItemQuerySet[Item, ItemQuerySet]` has no attribute `delete`"
Item.objects.delete()

# error: [invalid-field-lookup] "Model `Item` has no field `nme`"
Item.objects.cheap().filter(nme=1)
```

## The default manager

`_default_manager` is the manager the model's `Meta.default_manager_name` names, or else the first
manager declared in the mro: the nearest model's that declares one, in the order its body makes
them. `_base_manager` is the manager `Meta.base_manager_name` names, and a plain `Manager` without
one:

```py
from django.db import models

class PostQuerySet(models.QuerySet["Post"]): ...
class PostManager(models.Manager["Post"]): ...
class Plain(models.Model): ...

class Post(models.Model):
    posts = PostManager()
    published = PostQuerySet.as_manager()

class SubPost(Post): ...

reveal_type(Plain._default_manager)  # revealed: Manager[Plain, QuerySet[Plain, Plain]]
reveal_type(Post._default_manager)  # revealed: PostManager
reveal_type(SubPost._default_manager)  # revealed: PostManager
reveal_type(Post._base_manager)  # revealed: Manager[Post, QuerySet[Post, Post]]
```

A manager the model declares comes before one an abstract model it inherits declares:

```py
class Named(models.Model):
    named = PostManager()

    class Meta:
        abstract = True

class Mixed(Named):
    objects = models.Manager()

reveal_type(Mixed._default_manager)  # revealed: Manager[Mixed, QuerySet[Mixed, Mixed]]
```

A model with no manager of its own reads the name its first parent's `Meta` gives:

```py
class Entry(models.Model):
    entries = PostManager()
    objects = models.Manager()

    class Meta:
        default_manager_name = "objects"
        base_manager_name = "entries"

class Inheriting(Entry): ...

reveal_type(Entry._default_manager)  # revealed: Manager[Entry, QuerySet[Entry, Entry]]
reveal_type(Entry._base_manager)  # revealed: PostManager
reveal_type(Inheriting._default_manager)  # revealed: Manager[Inheriting, QuerySet[Inheriting, Inheriting]]
reveal_type(Inheriting._base_manager)  # revealed: PostManager
```

## A field of `_meta` by its name

`_meta.get_field()` reads a name as a lookup reads a segment of its path: a field the model has, by
its name or its attname, or a relation another model declares to it, by its query name, which it
gives as the field's `rel_class`. `pk` is no field's name, and `get_field` raises
`FieldDoesNotExist` for it as for any name of no field:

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
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Profile(models.Model):
    author = models.OneToOneField(Author, on_delete=models.CASCADE)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    editor = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="edited")

reveal_type(Book._meta.get_field("title"))  # revealed: CharField[str | int, str]
reveal_type(Book._meta.get_field("author_id"))  # revealed: ForeignKey[Author, Author]
reveal_type(Author._meta.get_field("book"))  # revealed: ManyToOneRel
reveal_type(Author._meta.get_field("edited"))  # revealed: ManyToOneRel
reveal_type(Author._meta.get_field("profile"))  # revealed: OneToOneRel

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `get_field`)"
Book._meta.get_field("titel")
# error: [invalid-field-lookup] "Model `Book` has no field `pk` (in `get_field`)"
Book._meta.get_field("pk")
# error: [invalid-field-lookup] "Model `Author` has no field `book_set` (in `get_field`)"
Author._meta.get_field("book_set")
```

The `_meta` of an instance may be a subclass's, which may have more fields:

`read.py`:

```py
from main import Book

def read(book: Book) -> None:
    reveal_type(book._meta.get_field("title"))  # revealed: CharField[str | int, str]
    book._meta.get_field("chapter")  # ok
```

## Queryset methods the stubs leave off `Manager`

django's `Manager` is a class `BaseManager.from_queryset(QuerySet)` makes, so it has every
`QuerySet` method `from_queryset()` copies, those the stubs declare only on `QuerySet` among them.
each returns what the manager's `get_queryset()` returns:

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

class BookQuerySet(models.QuerySet["Book"]):
    pass

class BookManager(models.Manager["Book"]):
    pass

class Book(models.Model):
    objects = models.Manager()
    custom = BookManager()
    made = models.Manager.from_queryset(BookQuerySet)()

reveal_type(Book.objects.fetch_mode(models.FETCH_PEERS))  # revealed: QuerySet[Book, Book]
reveal_type(Book.custom.fetch_mode(models.FETCH_PEERS))  # revealed: QuerySet[Book, Book]
reveal_type(Book.made.fetch_mode(models.FETCH_PEERS))  # revealed: BookQuerySet

# a property isn't copied, nor is a private method django doesn't mark
# error: [missing-attribute] "Object of type `Manager[Book, QuerySet[Book, Book]]` has no attribute `ordered`"
Book.objects.ordered
# error: [missing-attribute] "Object of type `Manager[Book, QuerySet[Book, Book]]` has no attribute `_chain`"
Book.objects._chain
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

reveal_type(Shelf.stock)  # revealed: Manager[Shelf, QuerySet[Shelf, Shelf]]
reveal_type(Shelf.stock.filter(width=1))  # revealed: QuerySet[Shelf, Shelf]
reveal_type(Shelf.custom.get(pk=1))  # revealed: Shelf
reveal_type(WideShelf.stock)  # revealed: Manager[WideShelf, QuerySet[WideShelf, WideShelf]]

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme`"
Shelf.stock.filter(nme=1)

# error: [invalid-field-lookup] "Model `WideShelf` has no field `nme`"
WideShelf.custom.filter(nme=1)
```

## The model of a manager in a `.by` file

A lookup written as an expression names the fields of the model the manager is read through:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```by
from django.db import models

class Crate(models.Model):
    label = models.CharField(max_length=40)

class Box(models.Model):
    weight = models.IntegerField()
    crate = models.ForeignKey(Crate, on_delete=models.CASCADE)

    stock = models.Manager()

Box.stock.filter(weight == 1)
Box.stock.filter(crate.label == "x")

# error: [invalid-field-lookup] "Model `Crate` has no field `lable` (in lookup `crate__lable`)"
Box.stock.filter(crate.lable == "x")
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

reveal_type(Post.objects)  # revealed: ManagerFromPublishedQuerySet[Post, PublishedQuerySet[Unknown, Unknown]]
reveal_type(Post.objects.published())  # revealed: PublishedQuerySet[Post, Post]
reveal_type(Post.objects.get(pk=1))  # revealed: Post
reveal_type(Post.via_from_queryset.model)  # revealed: type[Post]
reveal_type(Post.published_posts)  # revealed: PublishedManager[Post, QuerySet[Post, Post]]
reveal_type(Post.published_posts.get(pk=1))  # revealed: Post

# error: [invalid-field-lookup] "Model `Post` has no field `stat`"
Post.objects.published().filter(stat="draft")

# error: [invalid-field-lookup] "Model `Post` has no field `stat`"
Post.published_posts.filter(stat="draft")
```

## A queryset class that doesn't name its model in a `.by` file

A `.by` file can't name a model its class statement comes before, which the queryset class needn't:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```by
from django.db import models

class Crate(models.Model):
    label = models.CharField(max_length=40)

class BoxQuerySet(models.QuerySet):
    def heavy(self):
        return self.filter(weight__gt=10)

class Box(models.Model):
    weight = models.IntegerField()
    crate = models.ForeignKey(Crate, on_delete=models.CASCADE)

    objects = BoxQuerySet.as_manager()

reveal_type(Box.objects.heavy())  # revealed: BoxQuerySet[Box, Box]

# error: [invalid-field-lookup] "Model `Box` has no field `nme`"
Box.objects.filter(nme="x")

# error: [invalid-field-lookup] "Model `Crate` has no field `lable` (in lookup `crate__lable`)"
Box.objects.heavy().filter(crate.lable == "x")
```

## Lookups through a queryset whose model is a type variable

A lookup through a queryset or manager whose model is a type variable is checked against the model
the variable is bound to, and against each model a constrained variable stands for. A queryset or
manager class that doesn't name its model, and the class `from_queryset()` makes, stand for
whichever model they are used with, so a lookup inside them isn't checked:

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

class CrateQuerySet(models.QuerySet):
    def heavy(self):
        return self.filter(weight__gt=10)  # ok

class FromCrateManager(models.Manager.from_queryset(CrateQuerySet)):
    def heaviest(self):
        return self.heavy().filter(weight__gt=100)  # ok

class Box(models.Model):
    weight = models.IntegerField()

    objects = CrateQuerySet.as_manager()
    made = FromCrateManager()

    @classmethod
    def heavy_boxes(cls):
        # error: [invalid-field-lookup] "Model `Box` has no field `wieght` (in lookup `wieght__gt`)"
        return cls.objects.filter(wieght__gt=10)

class Shelf(models.Model):
    label = models.CharField(max_length=10)

M = TypeVar("M", bound=models.Model)
Storage = TypeVar("Storage", Box, Shelf)

def newest(rows: models.QuerySet[M]) -> models.QuerySet[M]:
    # error: [invalid-field-lookup] "Model `Model` has no field `created` (in lookup `created__gt`)"
    return rows.filter(created__gt=0)

def labelled(rows: models.QuerySet[Storage]) -> None:
    # error: [invalid-field-lookup] "Model `Box` has no field `label`"
    rows.filter(label="x")
```

## Lookups through a queryset whose model is a type variable in a `.by` file

A lookup written as an expression names the fields of the model a type variable is bound to:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```by
from django.db import models

class Crate(models.Model):
    label = models.CharField(max_length=40)

class Box(models.Model):
    weight = models.IntegerField()
    crate = models.ForeignKey(Crate, on_delete=models.CASCADE)

def heavy[B: Box](boxes: models.QuerySet[B]) -> models.QuerySet[B]:
    return boxes.filter(weight > 10)

def labelled[B: Box](boxes: models.QuerySet[B]) -> models.QuerySet[B]:
    # error: [invalid-field-lookup] "Model `Crate` has no field `lable` (in lookup `crate__lable`)"
    return boxes.filter(crate.lable == "x")
```

## A generic view that doesn't name its model

a generic view whose base is written without its type argument is read at the model django's
`get_queryset()` reads off the class: `queryset` where it is set, or else `model`. that is the
spelling plain django accepts, as django's own classes have no `__class_getitem__`:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Post(models.Model):
    title = models.CharField(max_length=100)
```

`main/views.py`:

```py
from django.views.generic import DetailView, ListView

from main.models import Author, Post

class PostDetail(DetailView):
    model = Post

    def heading(self) -> str:
        reveal_type(self.object)  # revealed: Post
        # error: [missing-attribute] "Object of type `Post` has no attribute `titel`"
        return self.object.titel

class RecentPosts(ListView):
    queryset = Post.objects.order_by("-pk")

class PostModel:
    model = Post

class MixedInDetail(PostModel, DetailView): ...

def _(detail: PostDetail, recent: RecentPosts, mixed: MixedInDetail):
    reveal_type(detail.get_object())  # revealed: Post
    reveal_type(recent.get_queryset())  # revealed: QuerySet[Post, Post]
    reveal_type(mixed.get_object())  # revealed: Post
```

a subclass of such a view inherits the model it was read at:

`main/subclasses.py`:

```py
from main.views import PostDetail

class PostDetailWithAuthor(PostDetail): ...

def _(detail: PostDetailWithAuthor):
    reveal_type(detail.get_object())  # revealed: Post
```

where django's answer can't be read off the class, the base stays as it is written: a
`get_queryset()` of the class's own returns whatever it likes, and a `queryset` of one model with a
`model` naming another leaves which one the view serves to the code that uses them:

`main/unread.py`:

```py
from django.views.generic import DetailView, ListView

from main.models import Author, Post

# error: [missing-type-argument]
class AuthorPosts(DetailView):
    model = Post

    def get_queryset(self):
        return Author.objects.all()

# error: [missing-type-argument]
class Mismatched(ListView):
    model = Author
    queryset = Post.objects.all()

# error: [missing-type-argument]
class Unread(DetailView): ...
```

## An edit view that doesn't name its model or form

an edit view's form is the `form_class` it sets, or else the `ModelForm` of its model that
`modelform_factory()` makes:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Post(models.Model):
    title = models.CharField(max_length=100)
```

`main/views.py`:

```py
from django import forms
from django.views.generic import CreateView, UpdateView

from main.models import Post

class PostForm(forms.ModelForm[Post]):
    class Meta:
        model = Post
        fields = ["title"]

class EditPost(UpdateView):
    model = Post
    fields = ["title"]

class NewPost(CreateView):
    model = Post
    form_class = PostForm

def _(edit: EditPost, new: NewPost):
    reveal_type(edit.get_form())  # revealed: ModelForm[Post]
    reveal_type(edit.get_object())  # revealed: Post
    reveal_type(new.get_form())  # revealed: PostForm
    reveal_type(new.object)  # revealed: Post | None
```

a `get_form_class()` of the view's own returns whatever form it likes, so the form isn't read, and
the view takes the form type these stubs default to:

`main/own.py`:

```py
from django.views.generic import UpdateView

from main.models import Post
from main.views import PostForm

class OwnFormClass(UpdateView):
    model = Post

    def get_form_class(self):
        return PostForm
```

## The fields of a model form

`ModelFormMetaclass` makes a model form's fields from `Meta.fields` as the class is made, and raises
a `FieldError` for a name that is neither a forward field of the model nor a field the form
declares: `pk`, an attname, a property and a reverse relation all raise:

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
from django import forms
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Post(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="posts")

    @property
    def heading(self) -> str:
        return self.title

class PostForm(forms.ModelForm[Post]):
    class Meta:
        model = Post
        fields = ["title", "author"]  # ok

class ExtraForm(forms.ModelForm[Post]):
    note = forms.CharField()

    class Meta:
        model = Post
        fields = ["title", "note"]  # ok

class TypoForm(forms.ModelForm[Post]):
    class Meta:
        model = Post
        # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Post` has no field `pk` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Post` has no field `author_id` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Post` has no field `heading` (in `fields`)"
        fields = ["titel", "pk", "author_id", "heading"]

class ReverseForm(forms.ModelForm[Author]):
    class Meta:
        model = Author
        # error: [invalid-field-lookup] "Model `Author` has no field `posts` (in `fields`)"
        fields = ["name", "posts"]
```

a field the form declares is one of its `declared_fields`: `DeclarativeFieldsMetaclass` walks the
mro from `object`, adding a name a class binds to a form field and taking out one a class binds to
`None`. any other attribute of the form or of django's form classes, a method included, is no field:

`declared.py`:

```py
from django import forms

from mdtest_snippet import Post

class Notes(forms.Form):
    note = forms.CharField()

class KeptForm(Notes, forms.ModelForm[Post]):
    # a binding that is neither a field nor `None` leaves the declared field as it was
    note = 3

    class Meta:
        model = Post
        fields = ["title", "note"]  # ok

class RemovedForm(Notes, forms.ModelForm[Post]):
    note = None

    class Meta:
        model = Post
        # error: [invalid-field-lookup] "Model `Post` has no field `note` (in `fields`)"
        fields = ["title", "note"]

class AttributeForm(forms.ModelForm[Post]):
    extra = 3

    def clean_extra(self) -> int:
        return 1

    class Meta:
        model = Post
        # error: [invalid-field-lookup] "Model `Post` has no field `media` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Post` has no field `extra` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Post` has no field `clean_extra` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Post` has no field `prefix` (in `fields`)"
        fields = ["media", "extra", "clean_extra", "prefix"]
```

`ModelFormOptions` reads each option off the `Meta` with `getattr`, so a `Meta` deriving from
another form's `Meta` names that form's model unless it names its own:

`inherited_meta.py`:

```py
from django import forms

from mdtest_snippet import Post

class PostForm(forms.ModelForm[Post]):
    class Meta:
        model = Post
        fields = ["title"]

class AuthorPostForm(PostForm):
    class Meta(PostForm.Meta):
        fields = ["title", "author"]  # ok

class TypoPostForm(PostForm):
    class Meta(PostForm.Meta):
        # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `fields`)"
        fields = ["titel"]
```

`fields_for_model` drops a name `Meta.exclude` lists before it reads `Meta.fields`, so where the
`Meta` sets `exclude` too, `fields` isn't read; and an `exclude` entry that names nothing excludes
nothing:

`exclude.py`:

```py
from django import forms

from mdtest_snippet import Post

class BothForm(forms.ModelForm[Post]):
    class Meta:
        model = Post
        fields = ["title", "titel"]
        exclude = ["titel", "nothing"]
```

## Fields a model form can't name

`fields_for_model` refuses a field that isn't editable with a `FieldError`, before it reads the
fields the form declares: one given `editable=False`, one `auto_now` or `auto_now_add` makes so
whatever `editable` says, and a `BinaryField`, which isn't editable unless it is given
`editable=True`. a name `Meta.exclude` lists is dropped first:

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
from django import forms
from django.db import models
from django.views.generic import CreateView

class Entry(models.Model):
    title = models.CharField(max_length=100)
    slug = models.SlugField(editable=False)
    created = models.DateTimeField(auto_now_add=True)
    updated = models.DateTimeField(auto_now=True, editable=True)
    published = models.DateField(auto_now=False)
    data = models.BinaryField()
    upload = models.BinaryField(editable=True)

class EntryForm(forms.ModelForm[Entry]):
    class Meta:
        model = Entry
        fields = ["title", "published", "upload"]  # ok

class StampForm(forms.ModelForm[Entry]):
    class Meta:
        model = Entry
        # error: [invalid-field-lookup] "`slug` of model `Entry` is not an editable field, which a model form can't name (in `fields`)"
        # error: [invalid-field-lookup] "`created` of model `Entry` is not an editable field, which a model form can't name (in `fields`)"
        # error: [invalid-field-lookup] "`updated` of model `Entry` is not an editable field, which a model form can't name (in `fields`)"
        # error: [invalid-field-lookup] "`data` of model `Entry` is not an editable field, which a model form can't name (in `fields`)"
        fields = ["slug", "created", "updated", "data"]

class DeclaredForm(forms.ModelForm[Entry]):
    created = forms.DateTimeField()

    class Meta:
        model = Entry
        # error: [invalid-field-lookup] "`created` of model `Entry` is not an editable field, which a model form can't name (in `fields`)"
        fields = ["created"]

class ExcludedForm(forms.ModelForm[Entry]):
    class Meta:
        model = Entry
        fields = ["title", "slug"]
        exclude = ["slug"]

class NewEntry(CreateView):
    model = Entry
    # error: [invalid-field-lookup] "`slug` of model `Entry` is not an editable field, which a model form can't name (in `fields`)"
    fields = ["title", "slug"]
```

## The fields of an edit view's form

`CreateView` and `UpdateView` make their form from `fields` with `modelform_factory()`, which raises
a `FieldError` for a name that is no field of the model: `pk`, an attname or a reverse relation
included. the model is the view's `model`, or else the model of its `queryset`:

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
from django import forms
from django.db import models
from django.views.generic import CreateView, UpdateView

class Author(models.Model):
    name = models.CharField(max_length=100)

class Post(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

class NewPost(CreateView):
    model = Post
    fields = ["title", "author"]  # ok

class TypoPost(CreateView):
    model = Post
    # error: [invalid-field-lookup] "Model `Post` has no field `titel` (in `fields`)"
    fields = ["titel"]

class EditPost(UpdateView):
    queryset = Post.objects.all()
    # error: [invalid-field-lookup] "Model `Post` has no field `pk` (in `fields`)"
    # error: [invalid-field-lookup] "Model `Post` has no field `author_id` (in `fields`)"
    fields = ["pk", "author_id"]

class EditAll(UpdateView):
    model = Post
    fields = "__all__"  # ok
```

a view given a `form_class` makes no form from `fields`, and django refuses the two together for
another reason, so `fields` isn't read there:

`both.py`:

```py
from django import forms
from django.views.generic import CreateView

from mdtest_snippet import Post

class PostForm(forms.ModelForm[Post]):
    class Meta:
        model = Post
        fields = ["title"]

class Both(CreateView):
    model = Post
    form_class = PostForm
    fields = ["titel"]
```

## A model form that doesn't name its model

a model form whose base is written without its type argument is read at the `model` of its `Meta`,
which `ModelFormMetaclass` reads with `getattr`, so a `Meta` the form inherits is read too:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main"]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Post(models.Model):
    title = models.CharField(max_length=100)
```

`main/forms.py`:

```py
from django import forms

from main.models import Post

class PostForm(forms.ModelForm):
    class Meta:
        model = Post
        fields = ["title"]

class PostMeta:
    class Meta:
        model = Post
        fields = ["title"]

class MixedInForm(PostMeta, forms.ModelForm): ...

def _(form: PostForm, mixed: MixedInForm):
    reveal_type(form.instance)  # revealed: Post
    reveal_type(form.save())  # revealed: Post
    reveal_type(mixed.instance)  # revealed: Post
    # error: [missing-attribute] "Object of type `Post` has no attribute `titel`"
    form.instance.titel
```

a form with no `Meta` to read stays as it is written:

`main/unread.py`:

```py
from django import forms

# error: [missing-type-argument]
class NoMeta(forms.ModelForm): ...
```

## A model admin that doesn't name its model

an admin site makes an instance of a `ModelAdmin` for each model it is registered for, and hands it
that model, so an admin whose base is written without its type argument is read at the models the
registrations that run as django is set up name it for. those are the registrations of the modules
django imports: each installed app's `admin` module, which the admin's autodiscovery imports, and
the modules those import:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)

class Tag(models.Model):
    label = models.CharField(max_length=100)

class Note(models.Model):
    label = models.CharField(max_length=100)
```

`main/admin.py`:

```py
from django.contrib import admin
from django.http import HttpRequest

from main import notes
from main.models import Author, Book, Tag
from main.shared import SharedAdmin

@admin.register(Book)
class BookAdmin(admin.ModelAdmin):
    def save_model(self, request: HttpRequest, obj, form, change: bool) -> None:
        reveal_type(obj)  # revealed: Book
        obj.title  # ok
        # error: [missing-attribute] "Object of type `Book` has no attribute `titel`"
        obj.titel

class AuthorAdmin(admin.ModelAdmin): ...

admin.site.register(Author, AuthorAdmin)

def _(author_admin: AuthorAdmin):
    reveal_type(author_admin.model)  # revealed: type[Author]

admin.site.register(Tag, SharedAdmin)
```

an admin registered for more than one model has an instance for each, so its methods see each model.
`notes` registers `SharedAdmin` for a second model as `admin` imports it:

`main/notes.py`:

```py
from django.contrib import admin

from main.models import Note
from main.shared import SharedAdmin

admin.site.register(Note, SharedAdmin)
```

`main/shared.py`:

```py
from django.contrib import admin
from django.http import HttpRequest

class SharedAdmin(admin.ModelAdmin):
    def has_add_permission(self, request: HttpRequest) -> bool:
        reveal_type(self.model)  # revealed: type[Note | Tag]
        return True
```

a registration in a module nothing imports never runs, and one that may not run can't be told, so an
admin registered only so, or nowhere, stays as it is written:

`main/unused.py`:

```py
import os

from django.contrib import admin

from main.models import Note

# error: [missing-type-argument]
class NeverAdmin(admin.ModelAdmin): ...

admin.site.register(Note, NeverAdmin)

# error: [missing-type-argument]
class MaybeAdmin(admin.ModelAdmin): ...

if os.environ.get("MAYBE") is not None:
    admin.site.register(Note, MaybeAdmin)
```

## A model admin of a project whose site class registers with a body of its own

a site class of the project's that gives `register` a body of its own may make an instance of any
admin for any model, and its body isn't read, so where `@admin.register(..., site=...)` or a call
may run it, no admin of the project is read at a model:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
```

`main/admin.py`:

```py
from typing import Any

from django.contrib import admin

from main.models import Author, Book

class Site(admin.AdminSite):
    def register(self, model_or_iterable: Any, admin_class: Any = None, **options: Any) -> None:
        super().register(model_or_iterable, admin_class, **options)
        super().register(Author, admin_class, **options)

site = Site()

@admin.register(Book, site=site)
class BookAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]
```

## A model admin handed to code other than a registration

a registration is made by code that holds the admin class, so an admin class the project hands to
anything but a registration that runs as django is set up may be registered by it for any model.
such an admin stays as it is written, wherever the code handing it over is: here a function the
module calls registers `CupAdmin` for `Cup`, which the module doesn't read, as well as the
registration for `Mug` it does:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Cup(models.Model):
    size = models.IntegerField()

class Mug(models.Model):
    size = models.IntegerField()

class Pot(models.Model):
    size = models.IntegerField()

class Jar(models.Model):
    size = models.IntegerField()

class Bin(models.Model):
    size = models.IntegerField()

class Lid(models.Model):
    size = models.IntegerField()

class Tag(models.Model):
    label = models.CharField(max_length=100)
```

`main/admin.py`:

```py
from django.contrib import admin

from main import bins, chosen, lids, listed, startup, tested
from main.models import Cup, Mug

class CupAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

def setup() -> None:
    admin.site.register(Cup, CupAdmin)

setup()
admin.site.register(Mug, CupAdmin)
```

so does an admin class put in a list:

`main/listed.py`:

```py
from django.contrib import admin

from main.models import Pot

class PotAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

admin_classes = [PotAdmin]
admin.site.register(Pot, PotAdmin)
```

a call of what may be anything may register any model, but an admin class only where it is handed
one, as `startup` is handed `JarAdmin`:

`main/startup.py`:

```py
from typing import Any

from django.contrib import admin

from main.models import Jar

def load() -> Any: ...

startup = load()
startup()

class JarAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

startup(JarAdmin)
admin.site.register(Jar, JarAdmin)
```

a name that may be bound to either of two admin classes hands over both:

`main/bins.py`:

```py
from django.contrib import admin

from main.models import Bin

class BinAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

admin.site.register(Bin, BinAdmin)
```

`main/lids.py`:

```py
from django.contrib import admin

from main.models import Lid

class LidAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

admin.site.register(Lid, LidAdmin)
```

`main/chosen.py`:

```py
import os

if os.environ.get("ROUND") is not None:
    from main.bins import BinAdmin as Chosen
else:
    from main.lids import LidAdmin as Chosen

def install(admin_class: object) -> None: ...

install(Chosen)
```

testing against an admin class, reading its attributes, naming it in an annotation or in `super()`,
and inheriting from it hand it to nothing:

`main/tested.py`:

```py
from django.contrib import admin
from django.http import HttpRequest

from main.models import Tag

class TagAdmin(admin.ModelAdmin):
    def get_queryset(self, request: HttpRequest):
        reveal_type(self.model)  # revealed: type[Tag]
        return super(TagAdmin, self).get_queryset(request)

admin.site.register(Tag, TagAdmin)

def is_tag_admin(model_admin: object) -> bool:
    return isinstance(model_admin, TagAdmin) or model_admin is TagAdmin

TagAdmin.list_display

class TagChildAdmin(TagAdmin): ...
```

## A model admin registered through a name bound to one of several

a registration whose admin class is a name bound to one of several, by a loop over a display of
them, a walrus or a conditional expression, registers one of those for a model it can't be told, so
each of them stays as it is written. an admin class it can't be stays read at the models it is
registered for:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Cup(models.Model):
    size = models.IntegerField()

class Mug(models.Model):
    size = models.IntegerField()

class Pot(models.Model):
    size = models.IntegerField()

class Jar(models.Model):
    size = models.IntegerField()

class Bin(models.Model):
    size = models.IntegerField()

class Lid(models.Model):
    size = models.IntegerField()
```

`main/admin.py`:

```py
from django.contrib import admin
from django.http import HttpRequest

from main import chosen, keyed, paired, walrus
from main.models import Cup

class CupAdmin(admin.ModelAdmin):
    def has_add_permission(self, request: HttpRequest) -> bool:
        reveal_type(self.model)  # revealed: type[Cup]
        return True

admin.site.register(Cup, CupAdmin)
```

a loop over a list display binds each of its elements, and over a tuple display a name is bound to
each of that tuple's, which nothing can change:

`main/paired.py`:

```py
from django.contrib import admin

from main.models import Mug, Pot

class MugAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]
class PotAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

for model, admin_class in [(Mug, MugAdmin)]:
    admin.site.register(model, admin_class)

PAIRS = ((Pot, PotAdmin),)

for pot, pot_admin in PAIRS:
    admin.site.register(pot, pot_admin)
```

so does one over the items of a dict display:

`main/keyed.py`:

```py
from django.contrib import admin

from main.models import Jar

class JarAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

for model, admin_class in {Jar: JarAdmin}.items():
    admin.site.register(model, admin_class)
```

`main/walrus.py`:

```py
from django.contrib import admin

from main.models import Bin

class BinAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

admin.site.register(Bin, chosen_admin := BinAdmin)
```

`main/chosen.py`:

```py
import os

from django.contrib import admin

from main.models import Lid

class LidAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

admin.site.register(Lid, LidAdmin if os.environ.get("LID") is not None else None)
```

## A model admin of a project registering an admin class taken from a list

a list a name is bound to may have had any admin class added to it by the time a loop reads it, so a
registration of what the loop binds may register any admin class for its model, and every admin
class stays as it is written, one registered by its name too:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Cup(models.Model):
    size = models.IntegerField()

class Mug(models.Model):
    size = models.IntegerField()
```

`main/admin.py`:

```py
from typing import Any

from django.contrib import admin

from main.models import Cup, Mug

class CupAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]
class MugAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

def found() -> Any: ...

admin.site.register(Cup, CupAdmin)

PAIRS = [(Mug, MugAdmin)]
PAIRS.append(found())

for model, admin_class in PAIRS:
    admin.site.register(model, admin_class)
```

## A model admin of a project registering a name a function declares `global`

a function that declares a name `global` binds it again whenever it is called, so a registration of
the name may register any admin class, even where the name is the one of an admin class:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Cup(models.Model):
    size = models.IntegerField()

class Mug(models.Model):
    size = models.IntegerField()
```

`main/admin.py`:

```py
from typing import Any

from django.contrib import admin

from main.models import Cup, Mug

class CupAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]
class MugAdmin(admin.ModelAdmin): ...  # error: [missing-type-argument]

def found() -> Any: ...
def swap() -> None:
    global MugAdmin
    MugAdmin = found()

admin.site.register(Cup, CupAdmin)
swap()
admin.site.register(Mug, MugAdmin)
```

## A model admin whose base is handed each class made from it

python hands a class it makes to its metaclass and to the `__init_subclass__` of the classes it
inherits from, which may register it for any model, so an admin class one of whose bases gives
`__init_subclass__` a body of the project's stays as it is written:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Cup(models.Model):
    size = models.IntegerField()

class Mug(models.Model):
    size = models.IntegerField()

class Pot(models.Model):
    size = models.IntegerField()

class Jug(models.Model):
    size = models.IntegerField()

class Pan(models.Model):
    size = models.IntegerField()
```

`main/admin.py`:

```py
from typing import Any

from django.contrib import admin

from main import meta, plain
from main.models import Cup, Mug

class Registering:
    def __init_subclass__(cls: Any, **kwargs: Any) -> None:
        super().__init_subclass__(**kwargs)
        admin.site.register(Cup, cls)

class MugAdmin(Registering, admin.ModelAdmin): ...  # error: [missing-type-argument]

admin.site.register(Mug, MugAdmin)
```

so does a metaclass of the project's:

`main/meta.py`:

```py
from typing import Any

from django.contrib import admin
from django.forms.widgets import MediaDefiningClass

from main.models import Jug, Pan

class RegisteringMeta(MediaDefiningClass):
    def __init__(cls, name: str, bases: tuple[type, ...], namespace: dict[str, Any]) -> None:
        super().__init__(name, bases, namespace)
        admin.site.register(Jug, cls)  # type: ignore

class PanAdmin(admin.ModelAdmin, metaclass=RegisteringMeta): ...  # error: [missing-type-argument]

admin.site.register(Pan, PanAdmin)
```

a base of django's, or one that leaves `__init_subclass__` alone, is handed nothing that registers:

`main/plain.py`:

```py
from django.contrib import admin
from django.http import HttpRequest

from main.models import Pot

class Plain:
    label = "plain"

class PotAdmin(Plain, admin.ModelAdmin):
    def has_add_permission(self, request: HttpRequest) -> bool:
        reveal_type(self.model)  # revealed: type[Pot]
        return True

admin.site.register(Pot, PotAdmin)
```

## A model admin read while the statement making a class runs

the values a class statement evaluates as it runs, such as a metaclass of the project's, are read as
python sees them then, before any registration django makes as it is set up has run, so no admin is
read at a model there. once the modules have run, each is read at the models registered for it:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main.apps.MainConfig",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Cup(models.Model):
    size = models.IntegerField()

class Mug(models.Model):
    size = models.IntegerField()
```

`main/apps.py`:

```py
from django.apps import AppConfig

class MainConfig(AppConfig):
    name = "main"

    def ready(self) -> None:
        from django.contrib import admin

        from main.models import Mug
        from main.shared import MugAdmin

        admin.site.register(Mug, MugAdmin)
```

`main/shared.py`:

```py
from django.contrib import admin
from django.forms.widgets import MediaDefiningClass
from django.http import HttpRequest

class Meta(MediaDefiningClass): ...
class CupAdmin(admin.ModelAdmin, metaclass=Meta): ...  # error: [missing-type-argument]

class MugAdmin(admin.ModelAdmin):
    def has_add_permission(self, request: HttpRequest) -> bool:
        reveal_type(self.model)  # revealed: type[Mug]
        return True
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Cup
from main.shared import CupAdmin

admin.site.register(Cup, CupAdmin)
```

## A generic view that doesn't name its model in a `.by` file

the model a `.by` file's view is read at is the type checker's alone: the transpiled class keeps its
base as written, since a subscript of django's class raises on plain django. a generic subclass of a
view stays generic, and its own subclass is read at its model:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```by
from django.db import models
from django.views.generic import DetailView

class Post(models.Model):
    title = models.CharField(max_length=100)

class PostDetail(DetailView):
    model = Post

class Titled[M: Post](DetailView[M]):
    def title(self) -> str:
        return self.get_object().title

class TitledPost(Titled):
    queryset = Post.objects.filter(title__startswith="a")

def _(detail: PostDetail, titled: TitledPost):
    reveal_type(detail.get_object())  # revealed: Post
    reveal_type(titled.get_object())  # revealed: Post
```

## Field descriptor reads

An unannotated field assignment reads as the field its constructor call makes, so instance reads
resolve through the ordinary descriptor protocol:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    age = models.IntegerField()
    birthday = models.DateField(null=True)

reveal_type(Author.name)  # revealed: _FieldDescriptor[CharField[str | int, str]]

author = Author.objects.get(pk=1)
reveal_type(author.name)  # revealed: str
reveal_type(author.age)  # revealed: int
reveal_type(author.birthday)  # revealed: date | None
```

A `DurationField` reads as a `timedelta` and is assigned a string too, and a nullable `BinaryField`
reads as its bytes or `None`:

```py
from django.db import models

class Clip(models.Model):
    length = models.DurationField()
    data = models.BinaryField(null=True)

clip = Clip.objects.get(pk=1)
reveal_type(clip.length)  # revealed: timedelta
reveal_type(clip.data)  # revealed: bytes | memoryview[Any] | None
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

A relation field reads as its `to=` model:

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

## Foreign keys whose `to` is a string

A string `to=` names the model django's app registry resolves once every model is registered:
`"self"` is the model the field is contributed to, `"Model"` a model of its own app, and
`"app_label.Model"` one of the app with that label. The field reads as one given that model, its
`<field>_id` column, lookups through it and the constructor included. A string `through=` names the
intermediate model the same way.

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

class Shelf(models.Model):
    name = models.CharField(max_length=100)

class Tag(models.Model):
    label = models.CharField(max_length=100)

class Item(models.Model):
    shelf = models.ForeignKey("Shelf", on_delete=models.CASCADE, related_name="items")
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE)
    display = models.OneToOneField("mdtest_snippet.shelf", on_delete=models.CASCADE, related_name="+")
    tags = models.ManyToManyField("Tag", through="Tagging")

class Tagging(models.Model):
    item = models.ForeignKey("Item", on_delete=models.CASCADE)
    tag = models.ForeignKey("Tag", on_delete=models.CASCADE)

item = Item.objects.get(pk=1)
reveal_type(item.shelf)  # revealed: Shelf
reveal_type(item.parent)  # revealed: Item | None
reveal_type(item.display)  # revealed: Shelf
reveal_type(item.shelf_id)  # revealed: int
reveal_type(item.parent_id)  # revealed: int | None
reveal_type(item.tags)  # revealed: ManyRelatedManager[Tag, Tagging]
reveal_type(item.tags.all())  # revealed: QuerySet[Tag, Tag]
reveal_type(Shelf.objects.get(pk=1).items)  # revealed: RelatedManager[Item, QuerySet[Item, Item]]

Item.objects.filter(shelf__name="x")  # ok

# error: [invalid-field-lookup] "Model `Shelf` has no field `nme` (in lookup `shelf__nme`)"
Item.objects.filter(shelf__nme="x")

shelf = Shelf.objects.get(pk=1)
Item(shelf=shelf, display=shelf)  # ok

# error: [invalid-argument-type]
Item(shelf=Tag.objects.get(pk=1))

# error: [invalid-assignment]
item.shelf = Tag.objects.get(pk=1)
```

## A relation's `on_delete` rule against the field

django's system checks refuse `on_delete=SET_NULL` on a relation field that can't be null
(`fields.E320`), and `on_delete=SET_DEFAULT` on one with no default (`fields.E321`).

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    editor = models.ForeignKey(Author, on_delete=models.SET_NULL, null=True, related_name="+")  # ok
    author = models.ForeignKey(Author, on_delete=models.SET_NULL)  # snapshot: invalid-model-definition
    # error: [invalid-model-definition] "Field specifies `on_delete=SET_NULL`, but cannot be null"
    reviewer = models.OneToOneField(Author, models.SET_NULL, null=False, related_name="+")

    owner = models.ForeignKey(Author, on_delete=models.SET_DEFAULT, default=1, related_name="+")  # ok
    # a default of `None` is a default too
    seller = models.ForeignKey(Author, on_delete=models.SET_DEFAULT, default=None, null=True, related_name="+")  # ok
    # error: [invalid-model-definition] "Field specifies `on_delete=SET_DEFAULT`, but has no default value"
    buyer = models.ForeignKey(Author, on_delete=models.SET_DEFAULT, related_name="+")
    # an annotation changes nothing about the field
    # error: [invalid-model-definition] "Field specifies `on_delete=SET_NULL`, but cannot be null"
    agent: "models.ForeignKey[Author, Author]" = models.ForeignKey(Author, on_delete=models.SET_NULL, related_name="+")
```

```snapshot
error[invalid-model-definition]: Field specifies `on_delete=SET_NULL`, but cannot be null
 --> src/mdtest_snippet.py:8:50
  |
8 |     author = models.ForeignKey(Author, on_delete=models.SET_NULL)  # snapshot: invalid-model-definition
  |                                                  ^^^^^^^^^^^^^^^
info: django's system checks refuse it as `fields.E320`
help: set `null=True` on the field, or change the `on_delete` rule
```

django checks the fields of the models it registers, which an abstract model is not, and a value
whose truth can't be told may be true. django copies the fields of an abstract model into each model
inheriting it, and checks the copy a model it registers has, so the refusal is reported on that
model:

```py
from django.db import models

class Writer(models.Model):
    name = models.CharField(max_length=100)

def nullable() -> bool:
    return True

class Stamped(models.Model):
    writer = models.ForeignKey(Writer, on_delete=models.SET_NULL, related_name="+")  # ok

    class Meta:
        abstract = True

class Article(models.Model):
    # these stubs deprecate a `null=` that isn't a literal
    writer = models.ForeignKey(Writer, on_delete=models.SET_NULL, null=nullable(), related_name="+")  # error: [deprecated]

# error: [invalid-model-definition] "Field `writer`, inherited from `Stamped`, specifies `on_delete=SET_NULL`, but cannot be null"
class Note(Stamped):
    pass

class Memo(Stamped):
    # a field of the model's own replaces the copy
    writer = models.ForeignKey(Writer, on_delete=models.SET_NULL, null=True, related_name="+")  # ok

class Sketch(Stamped):  # ok
    class Meta(Stamped.Meta):
        abstract = True

# error: [invalid-model-definition] "Field `writer`, inherited from `Stamped`, specifies `on_delete=SET_NULL`, but cannot be null"
class Doodle(Sketch):
    pass
```

## A relation to an abstract model

The app registry holds no abstract model, and django's system checks refuse a relation to a model it
doesn't hold (`fields.E300`):

```py
from django.db import models

class Stamped(models.Model):
    created = models.DateTimeField()

    class Meta:
        abstract = True

class Entry(models.Model):
    created = models.DateTimeField()

class Log(models.Model):
    entry = models.ForeignKey(Entry, on_delete=models.CASCADE, related_name="+")  # ok
    stamp = models.ForeignKey(Stamped, on_delete=models.CASCADE, related_name="+")  # snapshot: invalid-model-definition
    # error: [invalid-model-definition] "Field defines a relation with model `Stamped`, which is abstract"
    link = models.OneToOneField(to=Stamped, on_delete=models.CASCADE, related_name="+")
    # error: [invalid-model-definition] "Field defines a relation with model `Stamped`, which is abstract"
    stamps = models.ManyToManyField(Stamped, related_name="+")
```

```snapshot
error[invalid-model-definition]: Field defines a relation with model `Stamped`, which is abstract
  --> src/mdtest_snippet.py:14:31
   |
14 |     stamp = models.ForeignKey(Stamped, on_delete=models.CASCADE, related_name="+")  # snapshot: invalid-model-definition
   |                               ^^^^^^^
info: django's system checks refuse it as `fields.E300`
help: relate the field to a concrete model
```

django checks the fields of the models it registers, which an abstract model is not, and the copy of
a field a registered model has from an abstract one:

```py
from django.db import models

class Draft(models.Model):
    created = models.DateTimeField()

    class Meta:
        abstract = True

class Revisioned(models.Model):
    draft = models.ForeignKey(Draft, on_delete=models.CASCADE, related_name="+")  # ok

    class Meta:
        abstract = True

# error: [invalid-model-definition] "Field `draft`, inherited from `Revisioned`, defines a relation with model `Draft`, which is abstract"
class Page(Revisioned):
    pass

class Leaf(Page):  # ok
    pass
```

## A lazy reference to an abstract model

A relation naming an abstract model by a string is refused too: the app registry never resolves the
reference, so django's system checks refuse it (`fields.E300`), as a lazy reference to a model the
app doesn't provide (`fields.E307`). A name without an app label names a model of the field's own
app, the app of the model inheriting the field for a copy of an abstract model's:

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

class Draft(models.Model):
    class Meta:
        abstract = True

class Entry(models.Model):
    pass

class Log(models.Model):
    entry = models.ForeignKey("mdtest_snippet.Entry", on_delete=models.CASCADE, related_name="+")  # ok
    # error: [invalid-model-definition] "Field defines a relation with model `Draft`, which is abstract"
    draft = models.ForeignKey("mdtest_snippet.Draft", on_delete=models.CASCADE, related_name="+")
    # error: [invalid-model-definition] "Field defines a relation with model `Draft`, which is abstract"
    named = models.OneToOneField("Draft", on_delete=models.CASCADE, related_name="+")
    # error: [invalid-model-definition] "Field defines a relation with model `Draft`, which is abstract"
    drafts = models.ManyToManyField("mdtest_snippet.draft", related_name="+")

class Revisioned(models.Model):
    draft = models.ForeignKey("Draft", on_delete=models.CASCADE, related_name="+")  # ok

    class Meta:
        abstract = True

# error: [invalid-model-definition] "Field `draft`, inherited from `Revisioned`, defines a relation with model `Draft`, which is abstract"
class Page(Revisioned):
    pass
```

## A lazy reference to an app that isn't installed

The app registry holds only the models of the installed apps, so django's system checks refuse a
relation naming a model of an app that isn't installed (`fields.E300`), whether or not such a model
exists. The app label is matched exactly, as django matches it, and the fields checked are those of
the models of the installed apps, which a model's `Meta.app_label` may leave out:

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
from django.db import models

class Entry(models.Model):
    pass

class Log(models.Model):
    owner = models.ForeignKey("auth.User", on_delete=models.CASCADE, related_name="+")  # ok
    entry = models.ForeignKey("mdtest_snippet.Entry", on_delete=models.CASCADE, related_name="+")  # ok
    away = models.ForeignKey("nowhere.Item", on_delete=models.CASCADE, related_name="+")  # snapshot: invalid-model-definition
    # error: [invalid-model-definition] "Field defines a relation with model `Auth.User`, whose app `Auth` isn't installed"
    cased = models.OneToOneField("Auth.User", on_delete=models.CASCADE, related_name="+")
    # error: [invalid-model-definition] "Field defines a relation with model `nowhere.tag`, whose app `nowhere` isn't installed"
    tags = models.ManyToManyField("nowhere.tag", related_name="+")

class Stamped(models.Model):
    away = models.ForeignKey("nowhere.Item", on_delete=models.CASCADE, related_name="+")  # ok

    class Meta:
        abstract = True

# error: [invalid-model-definition] "Field `away`, inherited from `Stamped`, defines a relation with model `nowhere.Item`, whose app `nowhere` isn't installed"
class Stamp(Stamped):
    pass

# django checks the fields of the models of the installed apps alone
class Unchecked(models.Model):
    away = models.ForeignKey("nowhere.Item", on_delete=models.CASCADE, related_name="+")  # ok

    class Meta:
        app_label = "unchecked"
```

```snapshot
error[invalid-model-definition]: Field defines a relation with model `nowhere.Item`, whose app `nowhere` isn't installed
 --> src/mdtest_snippet.py:9:30
  |
9 |     away = models.ForeignKey("nowhere.Item", on_delete=models.CASCADE, related_name="+")  # snapshot: invalid-model-definition
  |                              ^^^^^^^^^^^^^^
info: django's system checks refuse it as `fields.E300`
help: add the app to `INSTALLED_APPS`, or relate the field to a model of an installed app
```

## Names a relation adds that clash

django's system checks refuse a relation whose reverse accessor or reverse query name clashes with
the name of a field of the model it points at (`fields.E302`, `fields.E303`), or with the reverse
accessor of another relation to it (`fields.E304`, `fields.E305`), on each field of the clash:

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

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class Gadget(models.Model):
    # error: [invalid-model-definition] "Reverse query name for `Gadget.a` clashes with reverse query name for `Gadget.b`"
    a = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="gadgets")  # snapshot: invalid-model-definition
    # error: [invalid-model-definition] "Reverse accessor `Shelf.gadgets` for `Gadget.b` clashes with reverse accessor for `Gadget.a`"
    # error: [invalid-model-definition] "Reverse query name for `Gadget.b` clashes with reverse query name for `Gadget.a`"
    b = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="gadgets")

class Target(models.Model):
    owner_set = models.IntegerField()
    holder = models.IntegerField()

class Owner(models.Model):
    # error: [invalid-model-definition] "Reverse accessor `Target.owner_set` for `Owner.target` clashes with field name `Target.owner_set`"
    target = models.ForeignKey(Target, on_delete=models.CASCADE)

class Holder(models.Model):
    # a related name that hides the relation adds no accessor
    target = models.ForeignKey(Target, on_delete=models.CASCADE, related_name="+")  # ok
    # error: [invalid-model-definition] "Reverse accessor `Target.holder` for `Holder.other` clashes with field name `Target.holder`"
    # error: [invalid-model-definition] "Reverse query name for `Holder.other` clashes with field name `Target.holder`"
    other = models.ForeignKey(Target, on_delete=models.CASCADE, related_name="holder")

class Pair(models.Model):
    # error: [invalid-model-definition] "Reverse accessor `Shelf.pair_set` for `Pair.x` clashes with reverse accessor for `Pair.y`"
    x = models.ForeignKey(Shelf, on_delete=models.CASCADE)
    # error: [invalid-model-definition] "Reverse accessor `Shelf.pair_set` for `Pair.y` clashes with reverse accessor for `Pair.x`"
    y = models.ForeignKey(Shelf, on_delete=models.CASCADE)
    p = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="+")  # ok
    q = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="+")  # ok
    # `x` and `y` have the default reverse query name `pair`, which no accessor has
    z = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="pairs")  # ok

class Node(models.Model):
    # error: [invalid-model-definition] "Reverse accessor `Node.parent` for `Node.parent` clashes with field name `Node.parent`"
    # error: [invalid-model-definition] "Reverse query name for `Node.parent` clashes with field name `Node.parent`"
    parent = models.ForeignKey("self", on_delete=models.CASCADE, related_name="parent")
```

```snapshot
error[invalid-model-definition]: Reverse accessor `Shelf.gadgets` for `Gadget.a` clashes with reverse accessor for `Gadget.b`
 --> src/mdtest_snippet.py:8:73
  |
8 |     a = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="gadgets")  # snapshot: invalid-model-definition
  |                                                                         ^^^^^^^^^
info: django's system checks refuse it as `fields.E304`
help: add or change a `related_name` argument to the definition for `Gadget.a` or `Gadget.b`
```

## Names a relation adds that clash, in a module other than `models`

django registers a model wherever the module creating it is, and checks its relations against every
other relation to the model they point at:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["shop"]
```

`shop/__init__.py`:

```py
```

`shop/models.py`:

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=10)
```

`shop/extra.py`:

```py
from django.db import models

from shop.models import Shelf

class Gadget(models.Model):
    # error: [invalid-model-definition] "Reverse accessor `Shelf.gadgets` for `Gadget.a` clashes with reverse accessor for `Gadget.b`"
    # error: [invalid-model-definition] "Reverse query name for `Gadget.a` clashes with reverse query name for `Gadget.b`"
    a = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="gadgets")
    # error: [invalid-model-definition] "Reverse accessor `Shelf.gadgets` for `Gadget.b` clashes with reverse accessor for `Gadget.a`"
    # error: [invalid-model-definition] "Reverse query name for `Gadget.b` clashes with reverse query name for `Gadget.a`"
    b = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="gadgets")
    c = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="spare_gadgets")  # ok
```

## A field default shared between instances

django's system checks warn of a `JSONField`, `ArrayField` or `HStoreField` default that is neither
`None` nor callable (`fields.E010`): every instance of the model is given that one value.

```py
from django.contrib.postgres.fields import ArrayField, HStoreField
from django.db import models

def empty_tags() -> list[str]:
    return []

class Book(models.Model):
    tags = models.JSONField(default=list)  # ok
    labels = models.JSONField(default=empty_tags)  # ok
    notes = models.JSONField(default=None, null=True)  # ok
    extra = models.JSONField()  # ok
    meta = models.JSONField(default={})  # snapshot: shared-field-default
    # error: [shared-field-default] "`JSONField` default is shared between all field instances"
    count = models.JSONField(default=0)
    # error: [shared-field-default] "`ArrayField` default is shared between all field instances"
    words = ArrayField(models.CharField(max_length=10), default=[])
    # error: [shared-field-default] "`HStoreField` default is shared between all field instances"
    attributes = HStoreField(default={})
    # other fields aren't checked
    title = models.CharField(max_length=100, default="")  # ok
```

```snapshot
warning[shared-field-default]: `JSONField` default is shared between all field instances
  --> src/mdtest_snippet.py:12:37
   |
12 |     meta = models.JSONField(default={})  # snapshot: shared-field-default
   |                                     ^^
info: django's system checks warn of it as `fields.E010`
help: use a callable that makes the value instead, such as `dict`
```

django checks the fields of the models it registers, which an abstract model is not, and the copy of
a field a registered model has from an abstract one:

```py
from django.db import models

class Tagged(models.Model):
    tags = models.JSONField(default=[])  # ok

    class Meta:
        abstract = True

# error: [shared-field-default] "Field `tags`, inherited from `Tagged`, has a `JSONField` default shared between all field instances"
class Post(Tagged):
    pass

class Page(Tagged):
    tags = models.JSONField(default=list)  # ok
```

## Instantiating an abstract model

django's `Model.__init__` raises `TypeError` for a model whose `Meta` is abstract:

```py
from django.db import models

class Stamped(models.Model):
    created = models.DateTimeField()

    class Meta:
        abstract = True

class Entry(Stamped):
    pass

Entry()  # ok
Stamped()  # snapshot: abstract-class-instantiation
```

```snapshot
error[abstract-class-instantiation]: Cannot instantiate abstract model `Stamped`
  --> src/mdtest_snippet.py:13:1
   |
13 | Stamped()  # snapshot: abstract-class-instantiation
   | ^^^^^^^^^ This call will raise `TypeError` at runtime
info: django's `Model.__init__` refuses a model whose `Meta` is abstract
```

`type[Stamped]` may be a concrete model, and a model's own `__init__` may not reach django's:

```py
from django.db import models

class Stamped(models.Model):
    created = models.DateTimeField()

    class Meta:
        abstract = True

class Placeholder(models.Model):
    def __init__(self) -> None:
        pass

    class Meta:
        abstract = True

def make(model: type[Stamped]) -> Stamped:
    return model()  # ok

Placeholder()  # ok
```

## Dynamic field facts degrade gracefully

Without a settings module, the installed apps can't be told, so neither can the model a string `to=`
other than `"self"` names. Neither can a non-literal `null=` be resolved statically, which these
stubs deprecate. The field keeps the gradual type the stubs' constructor gives it instead of
guessing:

```py
from django.db import models

def flag() -> bool:
    return True

class Author(models.Model):
    name = models.CharField(max_length=100, null=flag())  # error: [deprecated]

class Book(models.Model):
    author = models.ForeignKey("Author", on_delete=models.CASCADE)

author = Author.objects.get(pk=1)
book = Book.objects.get(pk=1)
reveal_type(author.name)  # revealed: Unknown
reveal_type(book.author)  # revealed: Any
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
    editor = models.ForeignKey(Author, on_delete=models.CASCADE, null=True, related_name="edited_books")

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
    book.pk = None  # ok
    book._state.adding = True
    book.save()

    reveal_type(book.pk)  # revealed: int
    reveal_type(book.id)  # revealed: int

def _(book: Book, key: int | None):
    book.id = None  # ok
    book.pk = key  # ok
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
from django.db import models

class Book(models.Model):
    isbn = models.CharField(max_length=13, primary_key=True)

reveal_type(Book.pk)  # revealed: property

def _(book: Book):
    reveal_type(book.isbn)  # revealed: str
    reveal_type(book.pk)  # revealed: str

    # `pk` is assigned whatever `isbn` is, which in the stubs takes an `int` too
    book.pk = "9780000000000"
    book.pk = models.F("isbn")
    book.pk = None  # error: [invalid-assignment]
    book.pk = b"9780000000000"  # error: [invalid-assignment]

    # This is an error now, `id` is not created when a custom primary key is defined.
    book.id  # error: [missing-attribute]

# Subclassing a model with a custom primary key inherits the primary key behavior and does not
# introduce an automatic `id` field.
class Ebook(Book):
    pass

def _(ebook: Ebook):
    reveal_type(ebook.isbn)  # revealed: str
    ebook.id  # error: [missing-attribute]

# An instance read back from a queryset is no different, and the diagnostic names the model:
class Sku(models.Model):
    code = models.CharField(max_length=10, primary_key=True)

sku = Sku.objects.get(pk="x")
reveal_type(sku.pk)  # revealed: str

# error: [missing-attribute] "Object of type `Sku` has no attribute `id`"
sku.id

# A key field's own value types come through `pk`, here a `UUIDField`'s, read as a `UUID` and
# assigned a `UUID` or a `str`:
import uuid

class Order(models.Model):
    reference = models.UUIDField(primary_key=True)

def _(order: Order, reference: uuid.UUID):
    reveal_type(order.pk)  # revealed: UUID
    order.pk = reference
    order.pk = str(reference)
    order.pk = 1  # error: [invalid-assignment]
    order.pk = None  # error: [invalid-assignment]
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

### ForeignKey and OneToOneField as primary keys

When a `OneToOneField` or `ForeignKey` is the primary key, `pk` has the value type of the related
model's primary key. In the following example, `Book.id` is a UUID field, so `ebook.pk` and
`review.pk` have type `UUID`, while their `book` attributes have type `Book`.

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
from django.db import models

class Book(models.Model):
    id = models.UUIDField(primary_key=True)
    isbn = models.CharField(max_length=13, unique=True)

class Ebook(models.Model):
    book = models.OneToOneField(Book, on_delete=models.CASCADE, primary_key=True)

class Review(models.Model):
    book = models.ForeignKey(Book, on_delete=models.CASCADE, primary_key=True)

def _(ebook: Ebook, review: Review):
    reveal_type(ebook.book)  # revealed: Book
    reveal_type(ebook.book_id)  # revealed: UUID
    reveal_type(ebook.pk)  # revealed: UUID
    ebook.pk = ebook.book_id
    ebook.pk = models.F("book_id")
    ebook.book_id = 42  # error: [invalid-assignment]
    ebook.pk = ebook.book  # error: [invalid-assignment]
    ebook.id  # error: [missing-attribute]

    reveal_type(review.book)  # revealed: Book
    reveal_type(review.book_id)  # revealed: UUID
    reveal_type(review.pk)  # revealed: UUID
    review.id  # error: [missing-attribute]

# With `to_field`, both `pk` and `<field>_id` have the referenced field's value type, even when it
# differs from the related model's primary key. Here, `to_field="isbn"` makes `pk` and `book_id` have
# type `str`, while `Book.pk` still has type `UUID`.
class EbookByIsbn(models.Model):
    book = models.OneToOneField(Book, to_field="isbn", on_delete=models.CASCADE, primary_key=True)

class ReviewByIsbn(models.Model):
    book = models.ForeignKey(Book, to_field="isbn", on_delete=models.CASCADE, primary_key=True)

def _(book: Book, ebook: EbookByIsbn, review: ReviewByIsbn):
    reveal_type(book.pk)  # revealed: UUID

    reveal_type(ebook.book)  # revealed: Book
    reveal_type(ebook.book_id)  # revealed: str
    reveal_type(ebook.pk)  # revealed: str

    reveal_type(review.book)  # revealed: Book
    reveal_type(review.book_id)  # revealed: str
    reveal_type(review.pk)  # revealed: str

# Here, `to_field="book"` names a relation that is itself the primary key of `Ebook`. Django stores
# the UUID from `ebook.book_id`, just as it would if we omitted `to_field`.
class EbookReview(models.Model):
    ebook = models.ForeignKey(Ebook, to_field="book", on_delete=models.CASCADE, primary_key=True)

def _(review: EbookReview):
    reveal_type(review.ebook)  # revealed: Ebook
    reveal_type(review.ebook_id)  # revealed: UUID
    reveal_type(review.pk)  # revealed: UUID
    review.ebook_id = str(review.ebook_id)
```

### Primary keys under multi-table inheritance

A child model's own `primary_key=True` field is its primary key, even when its parent has one of
another type:

```py
import uuid
from django.db import models

class Document(models.Model):
    reference = models.UUIDField(primary_key=True, default=uuid.uuid4)

class Page(Document):
    number = models.IntegerField(primary_key=True)

def _(page: Page):
    reveal_type(page.pk)  # revealed: int
    page.pk = 8
    page.pk = uuid.uuid4()  # error: [invalid-assignment]
```

Without one, Django makes the link to the first parent the primary key. The link holds the parent's
primary key, and `pk` is written through it whether the model declares the link or Django adds it:

```py
class Place(models.Model):
    name = models.CharField(max_length=100)

class Restaurant(Place):
    place = models.OneToOneField(Place, on_delete=models.CASCADE, parent_link=True, primary_key=True)

class Bistro(Place):
    pass

class Diner(Place, Document):
    pass

def _(restaurant: Restaurant, bistro: Bistro, diner: Diner):
    reveal_type(restaurant.pk)  # revealed: int
    reveal_type(bistro.pk)  # revealed: int
    reveal_type(diner.pk)  # revealed: int

    # the link's column takes what `Place`'s automatic key takes
    restaurant.pk = "1"
    bistro.pk = "1"
    restaurant.pk = 1.5  # error: [invalid-assignment]
    bistro.pk = 1.5  # error: [invalid-assignment]
```

### Primary keys of abstract models

An abstract model that declares a primary key has `pk` as its concrete subclasses do. The key a
field copied from an abstract parent declares outranks that of a concrete parent:

```py
import uuid
from django.db import models

class Keyed(models.Model):
    uid = models.UUIDField(primary_key=True, default=uuid.uuid4)

    class Meta:
        abstract = True

class Document(models.Model):
    reference = models.CharField(max_length=10, primary_key=True)

class Note(Keyed, Document):
    pass

reveal_type(Keyed.pk)  # revealed: property

def _(keyed: Keyed, note: Note):
    reveal_type(keyed.pk)  # revealed: UUID
    keyed.pk = 1  # error: [invalid-assignment]
    reveal_type(note.pk)  # revealed: UUID
```

Django gives an abstract model no automatic key, so one that declares none keeps the stubs' `pk`:

```py
class Named(models.Model):
    name = models.CharField(max_length=10)

    class Meta:
        abstract = True

def _(named: Named):
    reveal_type(named.pk)  # revealed: Any
```

### Primary keys of proxy models

A proxy model has the primary key of the model it stands for:

```py
from django.db import models

class Base(models.Model):
    pass

class Numbered(Base):
    number = models.IntegerField(primary_key=True)

class NumberedProxy(Numbered):
    class Meta:
        proxy = True

def _(proxy: NumberedProxy):
    reveal_type(proxy.pk)  # revealed: int
```

### Values a primary key takes

A key is read as one type and given as another, as a field is: under its own name and as `pk` it
takes what its field takes, in a lookup, in `create()`, in the constructor and when it is assigned.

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
import uuid

from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Token(models.Model):
    uid = models.UUIDField(primary_key=True, default=uuid.uuid4)

class Coded(models.Model):
    code = models.CharField(max_length=10, primary_key=True)

    class Meta:
        abstract = True

class Shelf(Coded):
    pass

class Profile(models.Model):
    author = models.OneToOneField(Author, primary_key=True, on_delete=models.CASCADE)

class Editor(Author):
    desk = models.CharField(max_length=10)
```

The `id` django adds is an `AutoField`.

`automatic_key.py`:

```py
from django.db.models import F, OuterRef, Subquery, Value
from main import Author

def _(author: Author):
    Author.objects.filter(pk="3", id=F("pk"))  # ok
    Author.objects.filter(pk=OuterRef("pk"), id__in=Subquery(Author.objects.values("pk")))  # ok
    Author.objects.create(id="5", name="x")  # ok
    Author(id=1, pk=Value(1))  # ok
    author.id = "3"  # ok

    reveal_type(author.id)  # revealed: int

    # error: [invalid-field-lookup] "Value for `pk` has type `Author`, but `Author` expects `int | str | None | Combinable`"
    Author.objects.filter(pk=author)
    # error: [invalid-field-lookup] "Value for `id` has type `Literal[b"3"]`, but `Author` expects `int | str | None | Combinable`"
    Author.objects.filter(id=b"3")
    Author(id=b"3")  # error: [invalid-argument-type]
    author.id = b"3"  # error: [invalid-assignment]
```

A key the model declares takes what its field does, a key inherited from an abstract model included.

`declared_key.py`:

```py
from django.db.models import F
from main import Shelf, Token

def _(token: Token):
    Token.objects.filter(pk="00000000-0000-0000-0000-000000000001")  # ok
    Token.objects.filter(pk=token.uid)  # ok
    Shelf.objects.filter(pk=F("code"))  # ok
    Shelf(pk="a")  # ok
    Token.objects.filter(pk=1)  # ok

    # error: [invalid-field-lookup] "Value for `pk` has type `Literal[b"1"]`, but `Token` expects `str | UUID | Combinable | int | None`"
    Token.objects.filter(pk=b"1")
    Shelf(pk=b"a")  # error: [invalid-argument-type]
```

A key that is a relation is that relation under the name `pk`: a lookup through it takes a row of
the model it points at and goes on into that model. The link of a multi-table child is such a key.

`relation_key.py`:

```py
from main import Author, Editor, Profile

def _(author: Author):
    Profile.objects.filter(pk=author)  # ok
    Profile.objects.filter(pk__name="x")  # ok
    Editor.objects.filter(pk=author, id="3")  # ok
    Editor(id="3", author_ptr_id="3")  # ok

    # error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `pk__nme`)"
    Profile.objects.filter(pk__nme="x")
```

## Foreign key IDs

### Automatic primary key

A `ForeignKey` field `author` can be used to access the referenced `Author` instance via `.author`.
It also creates an `.author_id` attribute which contains that instance's primary-key value:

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
from django.db import models

class Author(models.Model):
    pass

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    editor = models.ForeignKey(to=Author, on_delete=models.SET_NULL, null=True, related_name="edited_books")

def _(book: Book):
    reveal_type(book.author)  # revealed: Author
    reveal_type(book.author_id)  # revealed: int

    reveal_type(book.editor)  # revealed: Author | None
    reveal_type(book.editor_id)  # revealed: int | None

    book.editor = None
    book.author = None  # error: [invalid-assignment]

# The ID accepts the target field's input types, `None` among them where the target's key takes
# it, as an automatic primary key does
def _(book: Book):
    book.author_id = "1"
    book.author_id = models.F("author_id")
    book.author_id = book.author  # error: [invalid-assignment]
    book.author_id = None  # ok

    book.editor_id = None
    book.editor_id = object()  # error: [invalid-assignment]

# A `ForeignKey` adds a reverse accessor to the related model. By default, its name is the lowercase
# source model name followed by `_set`. The `related_name` parameter overrides this name:
def _(author: Author):
    reveal_type(author.book_set.all())  # revealed: QuerySet[Book, Book]
    reveal_type(author.edited_books.all())  # revealed: QuerySet[Book, Book]

# Setting `related_name="+"` disables the reverse accessor:
class Review(models.Model):
    reviewer = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="+")

def _(author: Author):
    author.review_set  # error: [missing-attribute]
```

### Inherited foreign key ID annotation

Django installs the foreign key ID's descriptor on the model itself, ahead of the bases it inherits
in the MRO, so an annotation on a base class is shadowed: the ID reads the column's value and
accepts what the column does.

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
from django.db import models

class Author(models.Model):
    pass

class BookAnnotations:
    author_id: int

class Book(BookAnnotations, models.Model):
    author = models.ForeignKey("Author", on_delete=models.CASCADE)

def _(book: Book):
    reveal_type(book.author_id)  # revealed: int
    book.author_id = "1"  # ok
```

### Custom primary key

The type of `<field>_id` follows the related model's primary key, which need not be an integer:

```py
from django.db import models

class Book(models.Model):
    isbn = models.CharField(max_length=13, primary_key=True)

class Review(models.Model):
    book = models.ForeignKey(Book, on_delete=models.SET_NULL, null=True)

def _(review: Review):
    reveal_type(review.book)  # revealed: Book | None

    reveal_type(review.book_id)  # revealed: str | None
    review.book_id = 123
    review.book_id = None
```

### Explicit target field

With `to_field`, `<field>_id` contains the value of that field instead of the primary key. In the
following example, the foreign key refers to the nullable `isbn` field. Every review must reference
a book, so `review.book_id` cannot be `None`.

```py
from django.db import models

class Book(models.Model):
    id = models.UUIDField(primary_key=True)
    isbn = models.CharField(max_length=13, unique=True, null=True)

class Review(models.Model):
    book = models.ForeignKey(Book, to_field="isbn", on_delete=models.CASCADE)

def _(review: Review):
    reveal_type(review.book)  # revealed: Book

    reveal_type(review.book_id)  # revealed: str
    review.book_id = 123
    # the ID takes what the target field takes, and `isbn` takes `None`
    review.book_id = None  # ok
```

### Values an attname takes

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
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    isbn = models.CharField(max_length=13, unique=True)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    editor = models.ForeignKey(Author, on_delete=models.SET_NULL, null=True, related_name="+")

class Review(models.Model):
    book = models.ForeignKey(Book, to_field="isbn", on_delete=models.CASCADE)
```

In a lookup, django reads an attname as the relation itself: `author_id` is the field `author`
there, which takes a row of `Author` as well as a key, and which a lookup goes on through.
`update()` reads its keywords the same way.

`lookups.py`:

```py
from django.db.models import F, OuterRef
from main import Author, Book

def _(author: Author):
    Book.objects.filter(author_id=author)  # ok
    Book.objects.filter(author_id=F("id"), editor_id=OuterRef("pk"))  # ok
    Book.objects.filter(author_id__in=Author.objects.all(), author_id__name="x")  # ok
    Book.objects.update(author_id=author, editor_id=F("author_id"))  # ok

    # error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author_id__nme`)"
    Book.objects.filter(author_id__nme="x")
```

Assigned, an attname holds the key of the row the relation points at, so it takes what that key
takes and no row: in `create()`, in the constructor and as an attribute. With `to_field`, it takes
what the field it names takes.

`assignments.py`:

```py
from django.db.models import F, Value
from main import Author, Book, Review

def _(author: Author, book: Book, review: Review):
    Book.objects.create(isbn="9", author_id="1")  # ok
    Book(author_id="1", editor_id=Value(1))  # ok
    book.author_id = "1"  # ok
    book.editor_id = None  # ok
    book.author_id = None  # ok
    Review.objects.create(book_id="9780000000000")  # ok
    review.book_id = F("book_id")  # ok

    # error: [invalid-field-lookup] "Value for `author_id` has type `Author`, but `Book` expects `int | str | None | Combinable`"
    Book.objects.create(isbn="9", author_id=author)
    Book(author_id=author)  # error: [invalid-argument-type]
    book.author_id = author  # error: [invalid-assignment]
    review.book_id = b"9780000000000"  # error: [invalid-assignment]
```

Django keeps what is assigned to the automatic `id` or to an attname in the row, so a read after an
assignment is the value assigned, as it is for any attribute. A value the column's field only
converts when the row is saved, a string for an integer key, is not of the type the column reads as,
and the read keeps that type. `pk` is a property over the key's column, and is not narrowed.

`reads_after_assignment.py`:

```py
from main import Author, Book, Review

def takes_int(key: int) -> int:
    return key

def _(author: Author, book: Book, review: Review):
    reveal_type(book.author_id)  # revealed: int
    reveal_type(book.editor_id)  # revealed: int | None
    reveal_type(review.book_id)  # revealed: str

    book.editor_id = 5
    takes_int(book.editor_id)  # ok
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

## Constructor

The stubs declare `Model.__init__` as `(*args: Any, **kwargs: Any)`; ty synthesizes a precise
keyword-only signature from the field list instead. Every parameter is optional — requiredness is a
`full_clean`/`save` concern — and the automatic `id`, the `pk` alias and fk attnames are accepted
alongside the field names. Many-to-many values cannot be passed at construction.

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    birthday = models.DateField(null=True)

class Book(models.Model):
    title = models.TextField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    contributors = models.ManyToManyField(Author, related_name="contributed_books")

# revealed: (self: Author, /, *, name: str | int | Combinable = ..., birthday: str | date | None | Combinable = ..., id: int | str | None | Combinable = ..., pk: int | str | None | Combinable = ...) -> None
reveal_type(Author.__init__)

author = Author(name="x")
reveal_type(author)  # revealed: Author

book = Book(title="t", author=author, author_id=1)
Author(id=1)  # ok
Book(id=3, title="t", author_id="1")  # ok

# error: [unknown-argument] "Argument `nom` does not match any known parameter"
Author(nom="typo")

# error: [unknown-argument] "Argument `contributors` does not match any known parameter"
Book(contributors=[author])
```

## Constructor keywords for properties

`Model.__init__` assigns a keyword that names no field to the property of that name, so a property
with a setter is a constructor parameter, taking what its setter takes. A property without a setter
raises `AttributeError` when django assigns it, and a `cached_property` or a method is no property.

```py
from functools import cached_property

from django.db import models

class Named:
    @property
    def nick(self) -> str:
        return ""

    @nick.setter
    def nick(self, value: str) -> None: ...

class Person(Named, models.Model):
    name = models.CharField(max_length=100)

    @property
    def full(self) -> str:
        return self.name

    @full.setter
    def full(self, value: str) -> None:
        self.name = value

    @property
    def shout(self) -> str:
        return self.name.upper()

    @cached_property
    def initials(self) -> str:
        return self.name[:1]

Person(full="Ada Lovelace")  # ok
Person(nick="ada")  # ok

# error: [invalid-argument-type]
Person(full=1)

# error: [unknown-argument] "Argument `shout` does not match any known parameter"
Person(shout="ADA")

# error: [unknown-argument] "Argument `initials` does not match any known parameter"
Person(initials="A")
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
# TODO: Should be an missing-attribute error.
article.views

# This is correct:
Article(view_count=1)

# Using the original attribute name is incorrect.
Article(views=1)  # error: [unknown-argument]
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
reveal_type(author.book_set)  # revealed: RelatedManager[Book, QuerySet[Book, Book]]
reveal_type(author.book_set.all())  # revealed: QuerySet[Book, Book]
reveal_type(author.edited)  # revealed: RelatedManager[Book, QuerySet[Book, Book]]
reveal_type(author.profile)  # revealed: Profile

# `related_name="+"` disables the reverse accessor
# error: [missing-attribute]
author.proofreader_set
```

## Reverse accessors of relations in other modules

A relation declared in another module adds its accessor and its query name as well, where django
imports that module as it is set up: the modules of the apps the settings install, and what they
import. A string names its model by app label.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["library", "reviews"]
```

`library/__init__.py`:

```py
```

`library/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
```

`reviews/__init__.py`:

```py
```

`reviews/models.py`:

```py
from django.db import models
from library.models import Author

class Review(models.Model):
    text = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="reviews")

class Mention(models.Model):
    author = models.ForeignKey("library.Author", on_delete=models.CASCADE)
```

`library/views.py`:

```py
from library.models import Author

def _(author: Author):
    reveal_type(author.reviews)  # revealed: RelatedManager[Review, QuerySet[Review, Review]]
    reveal_type(author.mention_set)  # revealed: RelatedManager[Mention, QuerySet[Mention, Mention]]

    Author.objects.filter(reviews__text="x", mention__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Review` has no field `txet` (in lookup `reviews__txet`)"
    Author.objects.filter(reviews__txet="x")

    # error: [missing-attribute]
    author.review_set
```

## Reverse accessors of relations an installed library declares

An installed app's models are read from its source, as django imports them: django's own admin
declares `LogEntry.user` as a relation to `settings.AUTH_USER_MODEL`, which gives the project's user
model its `logentry_set`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "accounts",
]
AUTH_USER_MODEL = "accounts.Customer"
```

`accounts/__init__.py`:

```py
```

`accounts/models.py`:

```py
from django.contrib.auth.models import AbstractUser

class Customer(AbstractUser):
    pass
```

`accounts/views.py`:

```py
from accounts.models import Customer

def _(customer: Customer):
    reveal_type(customer.logentry_set)  # revealed: RelatedManager[LogEntry, QuerySet[LogEntry, LogEntry]]

    # error: [missing-attribute]
    customer.entry_set
```

## Reverse accessors of inherited relations

A relation an abstract model declares belongs to each concrete model inheriting it, and a
`Meta.default_related_name` names the accessor of every relation that gives no `related_name`. A
model inheriting from a concrete model gets a one-to-one link to it, so the parent has an accessor
named after the child.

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
reveal_type(author.post_set)  # revealed: RelatedManager[Post, QuerySet[Post, Post]]
reveal_type(author.notes)  # revealed: RelatedManager[Note, QuerySet[Note, Note]]
reveal_type(Place.objects.get(pk=1).restaurant)  # revealed: Restaurant

# error: [missing-attribute]
author.stamped_set

# error: [missing-attribute]
author.note_set
```

## Reverse accessors of relations to the model itself

A relation to `"self"` points at the model declaring it, so that model gets the reverse accessor,
named as for any other relation.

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
from django.db import models

class Node(models.Model):
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE)

class Branch(models.Model):
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE, related_name="children")
    graft = models.ForeignKey(to="self", null=True, on_delete=models.CASCADE, related_name="grafts")
    pruned = models.ForeignKey("self", null=True, on_delete=models.CASCADE, related_name="+")

class Twin(models.Model):
    other = models.OneToOneField("self", null=True, on_delete=models.CASCADE)

class Category(models.Model):
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE)

    class Meta:
        default_related_name = "subcategories"

reveal_type(Node.objects.get(pk=1).node_set)  # revealed: RelatedManager[Node, QuerySet[Node, Node]]

branch = Branch.objects.get(pk=1)
reveal_type(branch.children)  # revealed: RelatedManager[Branch, QuerySet[Branch, Branch]]
reveal_type(branch.grafts)  # revealed: RelatedManager[Branch, QuerySet[Branch, Branch]]

# error: [missing-attribute]
branch.branch_set

reveal_type(Twin.objects.get(pk=1).twin)  # revealed: Twin

category = Category.objects.get(pk=1)
reveal_type(category.subcategories)  # revealed: RelatedManager[Category, QuerySet[Category, Category]]

# error: [missing-attribute]
category.category_set

# A many-to-many relation to `"self"` is symmetrical unless `symmetrical=False` says otherwise, and a
# symmetrical one has no reverse side: the related name django gives it ends in `+`.
from django.db import models

class Person(models.Model):
    friends = models.ManyToManyField("self")
    followers = models.ManyToManyField("self", symmetrical=False, related_name="following")

class Fan(models.Model):
    idols = models.ManyToManyField("self", symmetrical=False)

person = Person.objects.get(pk=1)
reveal_type(person.following)  # revealed: ManyRelatedManager[Person, Unknown]

# error: [missing-attribute]
person.person_set

reveal_type(Fan.objects.get(pk=1).fan_set)  # revealed: ManyRelatedManager[Fan, Unknown]

# The model's own name names it too, in any case, as django's app registry looks a model up by its
# name in lower case. Only `"self"` makes a many-to-many relation symmetrical by default.
from django.db import models

class Folder(models.Model):
    parent = models.ForeignKey("folder", null=True, on_delete=models.CASCADE)

class Contact(models.Model):
    referrals = models.ManyToManyField("Contact")

class Peer(models.Model):
    peers = models.ManyToManyField("Peer", symmetrical=True)

reveal_type(Folder.objects.get(pk=1).folder_set)  # revealed: RelatedManager[Folder, QuerySet[Folder, Folder]]
reveal_type(Contact.objects.get(pk=1).contact_set)  # revealed: ManyRelatedManager[Contact, Unknown]

# error: [missing-attribute]
Peer.objects.get(pk=1).peer_set

# An `"app_label.Model"` reference names the model when the label is the model's own: its
# `Meta.app_label`, or else the label of the app containing its module, which the app registry
# decides. Without a `Meta.app_label`, the accessor may be there.
from django.db import models

class Labelled(models.Model):
    parent = models.ForeignKey("blog.Labelled", null=True, on_delete=models.CASCADE, related_name="kids")

    class Meta:
        app_label = "blog"

class Moved(models.Model):
    parent = models.ForeignKey("shop.Moved", null=True, on_delete=models.CASCADE, related_name="kids")

    class Meta:
        app_label = "blog"

class Unlabelled(models.Model):
    # error: [invalid-model-definition] "Field defines a relation with model `blog.Unlabelled`, whose app `blog` isn't installed"
    parent = models.ForeignKey("blog.Unlabelled", null=True, on_delete=models.CASCADE, related_name="kids")

reveal_type(Labelled.objects.get(pk=1).kids)  # revealed: RelatedManager[Labelled, QuerySet[Labelled, Labelled]]
reveal_type(Unlabelled.objects.get(pk=1).kids)  # revealed: RelatedManager[Unlabelled, QuerySet[Unlabelled, Unlabelled]]

# `shop.Moved` is another app's model
# error: [missing-attribute]
Moved.objects.get(pk=1).kids

# A relation to `"self"` declared on an abstract model is copied to each concrete model inheriting it,
# and points at that model.
from django.db import models

class Tree(models.Model):
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE, related_name="%(class)s_children")
    up = models.ForeignKey("self", null=True, on_delete=models.CASCADE)

    class Meta:
        abstract = True

class Section(Tree):
    pass

class Tag(Tree):
    pass

section = Section.objects.get(pk=1)
reveal_type(section.section_children)  # revealed: RelatedManager[Section, QuerySet[Section, Section]]
reveal_type(section.section_set)  # revealed: RelatedManager[Section, QuerySet[Section, Section]]

# error: [missing-attribute]
section.tag_children

# error: [missing-attribute]
section.tree_set
```

## Reverse accessors named with the app label

django formats a related name with the declaring model's app label too: the label its `Meta` gives,
or else the label of the installed app containing its module, which the app registry gives.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["blog"]
```

`blog/__init__.py`:

```py
```

`blog/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Comment(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(app_label)s_%(class)s_set")
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE, related_name="%(app_label)s_replies")

class Pin(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(app_label)s_pins")
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE, related_name="%(app_label)s_children")

    class Meta:
        app_label = "news"

author = Author.objects.get(pk=1)
reveal_type(author.blog_comment_set)  # revealed: RelatedManager[Comment, QuerySet[Comment, Comment]]
reveal_type(Comment.objects.get(pk=1).blog_replies)  # revealed: RelatedManager[Comment, QuerySet[Comment, Comment]]

# error: [missing-attribute]
author.news_comment_set

# error: [missing-attribute]
author.comment_set

reveal_type(author.news_pins)  # revealed: RelatedManager[Pin, QuerySet[Pin, Pin]]
reveal_type(Pin.objects.get(pk=1).news_children)  # revealed: RelatedManager[Pin, QuerySet[Pin, Pin]]

# error: [missing-attribute]
author.blog_pins

# error: [missing-attribute]
Pin.objects.get(pk=1).blog_children
```

## Reverse accessors of a field class of the project's own

A field class whose `__init__` hands its arguments on to django's constructor is read through it: a
keyword it sets in the `**kwargs` it hands on replaces the caller's, one it gives a default with
`setdefault` keeps the caller's, and a parameter of its own reaches django's as it is handed on, its
default included.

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
from typing import Any

from django.db import models

class HiddenFK(models.ForeignKey[Any, Any]):
    def __init__(self, to, on_delete, **kwargs):
        kwargs["related_name"] = "+"
        super().__init__(to, on_delete, **kwargs)

class NamedFK(models.ForeignKey[Any, Any]):
    def __init__(self, to, on_delete, **kwargs):
        kwargs.setdefault("related_name", "%(class)s_named")
        super().__init__(to, on_delete, **kwargs)

class PrefixFK(models.ForeignKey[Any, Any]):
    def __init__(self, to, on_delete, related_name="prefixed", **kwargs):
        super().__init__(to, on_delete, related_name=related_name, **kwargs)

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = HiddenFK(Author, on_delete=models.CASCADE, related_name="books")

class Memo(models.Model):
    author = HiddenFK(Author, on_delete=models.CASCADE)

class Note(models.Model):
    author = NamedFK(Author, on_delete=models.CASCADE)

class Essay(models.Model):
    author = NamedFK(Author, on_delete=models.CASCADE, related_name="essays")

class Letter(models.Model):
    author = PrefixFK(Author, on_delete=models.CASCADE)

author = Author.objects.get(pk=1)
reveal_type(author.note_named)  # revealed: RelatedManager[Note, QuerySet[Note, Note]]
reveal_type(author.essays)  # revealed: RelatedManager[Essay, QuerySet[Essay, Essay]]
reveal_type(author.prefixed)  # revealed: RelatedManager[Letter, QuerySet[Letter, Letter]]

# error: [missing-attribute]
author.books

# error: [missing-attribute]
author.book_set

# error: [invalid-field-lookup] "Model `Author` has no field `book` (in lookup `book__id`)"
Author.objects.filter(book__id=1)

# error: [missing-attribute]
author.memo_set

# error: [invalid-field-lookup] "Model `Author` has no field `memo` (in lookup `memo__id`)"
Author.objects.filter(memo__id=1)

# The commonest such class hands on whatever it is given, positional arguments included.
from typing import Any

from django.db import models

class PassFK(models.ForeignKey[Any, Any]):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)

class PassOneToOne(models.OneToOneField[Any, Any]):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = PassFK(Author, on_delete=models.CASCADE, related_name="books")

class Review(models.Model):
    author = PassFK(Author, models.CASCADE, "reviews")

class Talk(models.Model):
    author = PassFK(to=Author, on_delete=models.CASCADE)

class Profile(models.Model):
    author = PassOneToOne(Author, on_delete=models.CASCADE, related_name="bio")

class Node(models.Model):
    parent = PassFK("self", null=True, on_delete=models.CASCADE, related_name="children")

author = Author.objects.get(pk=1)
reveal_type(author.books)  # revealed: RelatedManager[Book, QuerySet[Book, Book]]
reveal_type(author.reviews)  # revealed: RelatedManager[Review, QuerySet[Review, Review]]
reveal_type(author.talk_set)  # revealed: RelatedManager[Talk, QuerySet[Talk, Talk]]
reveal_type(author.bio)  # revealed: Profile
reveal_type(Node.objects.get(pk=1).children)  # revealed: RelatedManager[Node, QuerySet[Node, Node]]

# error: [invalid-field-lookup] "Model `Author` has no field `book` (in lookup `book__id`)"
Author.objects.filter(book__id=1)
```

## Lookup, create, and field-name validation

The queryset API accepts `**kwargs` in the stubs; ty validates lookup keys, `create()` keywords, and
literal field-name arguments against the model's fields — the plugin's biggest module, re-derived
statically. Unknown lookups, relations to unresolved models, and non-literal keys are skipped rather
than risk a false positive.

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

# django makes a string of a pattern lookup's value
Author.objects.filter(name__startswith=1)  # ok

# error: [invalid-field-lookup] "Value for `age__gt` has type `list[int]`, but `Author` expects `SupportsInt | Buffer | str | ... omitted 3 union elements`"
Author.objects.filter(age__gt=[1])

# error: [invalid-field-lookup] "Model `Author` has no field `nom`"
Author.objects.create(nom="typo")

# error: [invalid-field-lookup] "Model `Author` has no field `bogus`"
Author.objects.order_by("bogus")

# error: [invalid-field-lookup] "Model `Author` has no field `nonfield` (in lookup `author__nonfield`)"
Book.objects.filter(author__nonfield="x")

# `distinct()`'s field names, a postgres feature, are resolved as `order_by()`'s are
Book.objects.distinct("title", "author__name")  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.distinct("titel")
```

`order_by()`, `earliest()` and `latest()` hand their names to `Query.add_ordering`, which reads a
leading `-` as descending and `?` alone as random. the other methods read a name as it is written:

`ordering.py`:

```py
from mdtest_snippet import Author

Author.objects.order_by("-name", "?")  # ok
Author.objects.latest("-age")  # ok
Author.objects.values("name")  # ok

# error: [invalid-field-lookup] "Model `Author` has no field `-name`"
Author.objects.values("-name")

# error: [invalid-field-lookup] "Model `Author` has no field `-name`"
Author.objects.only("-name")

# error: [invalid-field-lookup] "Model `Author` has no field `?`"
Author.objects.order_by("-?")
```

`only()` and `defer()` follow relations and read fields. the mask they build raises a `FieldError`
for a name after a field that is no relation, a transform django registers on the field included:

`loading.py`:

```py
from mdtest_snippet import Author, Book

Book.objects.only("title", "author__name")  # ok
Book.objects.defer("author__age")  # ok

# error: [invalid-field-lookup] "`name` of model `Author` is not a relation, which `only` can't follow to `lower`"
Author.objects.only("name__lower")

# error: [invalid-field-lookup] "`age` of model `Author` is not a relation, which `defer` can't follow to `year`"
Book.objects.defer("author__age__year")
```

## The lookups of a relation

django registers seven lookups on a relation, `exact`, `in`, `isnull`, `gt`, `gte`, `lt` and `lte`,
and raises `FieldError` for any other, `iexact` and `range` among them, whether the relation is a
foreign key, a one-to-one or a many-to-many field, or the reverse of one. a name after the relation
is read on the model it points at first:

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

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class Gadget(models.Model):
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)

class Tag(models.Model):
    gadgets = models.ManyToManyField(Gadget)

class Spec(models.Model):
    gadget = models.OneToOneField(Gadget, on_delete=models.CASCADE)

Gadget.objects.filter(shelf__exact=1, shelf__in=[1], shelf__isnull=False, shelf__gt=1)  # ok
Gadget.objects.filter(shelf__name__iexact="a", shelf__id__range=(1, 2))  # ok
Shelf.objects.filter(gadget__lte=1)  # ok
Tag.objects.filter(gadgets__gte=1, gadgets__shelf__name="a")  # ok

# error: [invalid-field-lookup] "Model `Shelf` has no field `iexact` (in lookup `shelf__iexact`)"
Gadget.objects.filter(shelf__iexact=1)
# error: [invalid-field-lookup] "Model `Shelf` has no field `range` (in lookup `shelf_id__range`)"
Gadget.objects.filter(shelf_id__range=(1, 2))
# error: [invalid-field-lookup] "Model `Gadget` has no field `range` (in lookup `gadget__range`)"
Shelf.objects.filter(gadget__range=(1, 2))
# error: [invalid-field-lookup] "Model `Gadget` has no field `iexact` (in lookup `gadgets__iexact`)"
Tag.objects.filter(gadgets__iexact=1)
# error: [invalid-field-lookup] "Model `Shelf` has no field `bogus` (in lookup `gadgets__shelf__bogus`)"
Tag.objects.filter(gadgets__shelf__bogus=1)
# error: [invalid-field-lookup] "Model `Tag` has no field `range` (in lookup `tag__range`)"
Gadget.objects.filter(tag__range=(1, 2))
# error: [invalid-field-lookup] "Model `Gadget` has no field `range` (in lookup `gadget__range`)"
Spec.objects.filter(gadget__range=(1, 2))
# error: [invalid-field-lookup] "Model `Spec` has no field `iexact` (in lookup `spec__iexact`)"
Gadget.objects.filter(spec__iexact=1)
```

## The lookups and transforms of a field

The names after the field a filter's keyword reaches are lookups and transforms of the field: those
registered on its class, or on a class it inherits from. django raises `FieldError` for any other:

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

class Book(models.Model):
    title = models.CharField(max_length=10)
    published = models.DateField()

Book.objects.filter(title__iexact="a", published__year__gt=2000, published__year=2000)  # ok

# error: [invalid-field-lookup] "Unsupported lookup `startwith` for `CharField` or join on the field not permitted (in lookup `title__startwith`)"
Book.objects.filter(title__startwith="a")
```

A transform's lookups are read off its own class, then off its output field, which for `year` is an
`IntegerField`. django names the lookups from the first it refuses on:

`transforms.py`:

```py
from mdtest_snippet import Book

# error: [invalid-field-lookup] "Unsupported lookup `bogus` for `IntegerField` or join on the field not permitted (in lookup `published__year__bogus`)"
Book.objects.filter(published__year__bogus=1)

# error: [invalid-field-lookup] "Unsupported lookup `lower__startswith` for `CharField` or join on the field not permitted (in lookup `title__lower__startswith`)"
Book.objects.filter(title__lower__startswith="a")
```

`values()`, `order_by()` and `F()` read the names after a field as transforms alone, and name the
first of them when they refuse one:

`reads.py`:

```py
from django.db.models import F
from mdtest_snippet import Book

Book.objects.values("published__year")  # ok
Book.objects.order_by("-published__year")  # ok

# error: [invalid-field-lookup] "Cannot resolve keyword `iexact` into field. Join on `title` not permitted (in `values` path `title__iexact`)"
Book.objects.values("title__iexact")

# error: [invalid-field-lookup] "Cannot resolve keyword `year` into field. Join on `published` not permitted (in `order_by` path `published__year__gt`)"
Book.objects.order_by("published__year__gt")

# error: [invalid-field-lookup] "Cannot resolve keyword `bogus` into field. Join on `title` not permitted (in `annotate` path `title__bogus`)"
Book.objects.annotate(n=F("title__bogus"))
```

## Lookups the project registers

A lookup or a transform registered on a field class by any module the project may import is one of
the field's, and of every field class inheriting from it, whether it is registered with a decorator,
by a call, or by a function the class is handed to:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

`lookups.py`:

```py
from django.db import models

@models.CharField.register_lookup
class NotEqual(models.Lookup):
    lookup_name = "ne"

class Reversed(models.Transform):
    lookup_name = "reversed"

def install(field, lookup):
    field.register_lookup(lookup)

@models.ForeignKey.register_lookup
class Within(models.Lookup):
    lookup_name = "within"
```

```py
from django.db import models
from lookups import Reversed, install

class Code(models.CharField): ...
class Hidden(models.TextField): ...

install(Hidden, Reversed)

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class Item(models.Model):
    code = Code(max_length=10)
    hidden = Hidden()
    body = models.TextField()
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)

Item.objects.filter(code__ne="a", hidden__reversed="a", hidden__reversed__startswith="a")  # ok
Item.objects.filter(shelf__within=1)  # ok

# error: [invalid-field-lookup] "Unsupported lookup `ne` for `TextField` or join on the field not permitted (in lookup `body__ne`)"
Item.objects.filter(body__ne="a")

# error: [invalid-field-lookup] "Unsupported lookup `reversed` for `TextField` or join on the field not permitted (in lookup `body__reversed`)"
Item.objects.filter(body__reversed="a")
```

## A lookup renamed outside its class

A registration given no name keys the lookup by the `lookup_name` it has when the registration runs.
A module that writes the `lookup_name` of a lookup class outside its body may run before or after a
registration of that class, or of a class inheriting the name, so the lookups of the field classes
they are registered on are left alone. A write to an instance's `lookup_name`, as django's own
`Extract` makes in `__init__`, renames nothing:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

`lookups.py`:

```py
from django.db import models

class Renamed(models.Transform):
    lookup_name = "before"

class Inheriting(Renamed): ...

class Kept(models.Transform):
    lookup_name = "kept"

    def __init__(self, expression):
        super().__init__(expression)
        self.lookup_name = "instance"

models.DecimalField.register_lookup(Renamed)
models.FloatField.register_lookup(Inheriting)
models.IntegerField.register_lookup(Kept)
```

`rename.py`:

```py
from lookups import Renamed

Renamed.lookup_name = "after"
```

```py
from django.db import models

class Item(models.Model):
    price = models.DecimalField(max_digits=5, decimal_places=2)
    weight = models.FloatField()
    count = models.IntegerField()

Item.objects.filter(price__after=1, price__before=1)  # ok
Item.objects.filter(weight__after=1, weight__before=1)  # ok
Item.objects.filter(count__kept=1)  # ok

# error: [invalid-field-lookup] "Unsupported lookup `instance` for `IntegerField` or join on the field not permitted (in lookup `count__instance`)"
Item.objects.filter(count__instance=1)
```

## Lookups through a many-to-many relation

A path through a many-to-many relation ends on a relation of its through model, which django reads
the lookups after the path from: the one to the model the path reaches. A through model django makes
for a field given none relates to each side with a `ForeignKey`, and so does this one:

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

class Tag(models.Model):
    name = models.CharField(max_length=10)

class Tagging(models.Model):
    item = models.ForeignKey("Item", on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)

class Item(models.Model):
    tags = models.ManyToManyField(Tag, through=Tagging)

Item.objects.filter(tags__isnull=True)  # ok
Tag.objects.filter(item__in=[1])  # ok

# error: [invalid-field-lookup] "Model `Tag` has no field `nme` (in lookup `tags__nme`)"
Item.objects.filter(tags__nme=1)

# error: [invalid-field-lookup] "Model `Item` has no field `nme` (in lookup `item__nme`)"
Tag.objects.filter(item__nme=1)
```

## Lookups that can't be read are left alone

A field class that answers lookups or transforms itself, as `JSONField` answers any key with a
transform, may take any name, and so may one whose lookups a registration that can't be read
changes:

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

class Picky(models.IntegerField):
    def get_lookup(self, lookup_name):
        return super().get_lookup(lookup_name)

class Loose(models.IntegerField): ...

def made() -> type[models.Lookup]:
    raise NotImplementedError

Loose.register_lookup(made())

class Item(models.Model):
    picky = Picky()
    loose = Loose()
    data = models.JSONField()

Item.objects.filter(picky__anything=1, loose__anything=1, data__anything=1)  # ok
Item.objects.values("data__anything")  # ok
```

## Lookups an installed app's `ready()` registers

django runs the `ready()` of the config of each installed app, so what it registers there is a
lookup only where the app is installed. `django.contrib.postgres` registers `unaccent` on
`CharField` so:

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

class Book(models.Model):
    title = models.CharField(max_length=10)

# error: [invalid-field-lookup] "Unsupported lookup `unaccent` for `CharField` or join on the field not permitted (in lookup `title__unaccent`)"
Book.objects.filter(title__unaccent="a")
```

## Lookups the `ready()` of an installed app registers

With `django.contrib.postgres` installed, `unaccent` is a lookup of `CharField`:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.postgres", "mdtest_snippet"]
```

```py
from django.db import models

class Book(models.Model):
    title = models.CharField(max_length=10)

Book.objects.filter(title__unaccent="a")  # ok
```

## `None` as the value of a lookup

django builds `exact` and `iexact` given `None` as `isnull=True`, and raises `ValueError` for `None`
as the value of any other lookup, whether the field is nullable or not. A field whose own
`get_prep_value` may make something else of `None` prepares the value of a lookup that prepares it,
such as `gt`, but not of one that doesn't, such as `startswith`:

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
    name = models.CharField(max_length=100, null=True)

class Book(models.Model):
    pages = models.IntegerField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

class NullAsZero(models.IntegerField):
    def get_prep_value(self, value: object) -> object:
        return 0 if value is None else super().get_prep_value(value)

class Score(models.Model):
    points = NullAsZero()

def pick(count: int | None):
    Book.objects.filter(pages=None)  # ok
    Book.objects.filter(pages__exact=None)  # ok
    Author.objects.filter(name__iexact=None)  # ok
    Book.objects.filter(author=None)  # ok
    Book.objects.filter(author__exact=None)  # ok
    Book.objects.filter(pages=count)  # ok
    Score.objects.filter(points__gt=None)  # ok

    Book.objects.filter(pages__gt=None)  # snapshot: invalid-field-lookup
    # error: [invalid-field-lookup] "Value for `name__startswith` has type `None`, but `Author` refuses `None` for it"
    Author.objects.filter(name__startswith=None)
    # error: [invalid-field-lookup] "Value for `name__isnull` has type `None`, but `Author` refuses `None` for it"
    Author.objects.exclude(name__isnull=None)
    # error: [invalid-field-lookup] "Value for `pages__lte` has type `int | None`, but `Book` refuses `None` for it"
    Book.objects.filter(pages__lte=count)
    # error: [invalid-field-lookup] "Value for `author__gt` has type `None`, but `Book` refuses `None` for it"
    Book.objects.filter(author__gt=None)
    # error: [invalid-field-lookup] "Value for `author__name__regex` has type `None`, but `Book` refuses `None` for it"
    Book.objects.filter(author__name__regex=None)
    # error: [invalid-field-lookup] "Value for `points__startswith` has type `None`, but `Score` refuses `None` for it"
    Score.objects.filter(points__startswith=None)
```

```snapshot
error[invalid-field-lookup]: Value for `pages__gt` has type `None`, but `Book` refuses `None` for it
  --> src/mdtest_snippet.py:26:25
   |
26 |     Book.objects.filter(pages__gt=None)  # snapshot: invalid-field-lookup
   |                         ^^^^^^^^^^^^^^
info: django raises `ValueError` for `None` as the value of any lookup but `exact` and `iexact`
```

## `None` as the value of a lookup on the automatic key

django makes the automatic `id` of a model from the field class the `default_auto_field` of its
app's config names, which is the `DEFAULT_AUTO_FIELD` setting unless the config gives its own, and a
lookup on the key, by `id` or by `pk`, prepares its value as that class does. a model inheriting its
key from a parent has the parent's `id`:

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet", "boxes.apps.BoxesConfig"]
DEFAULT_AUTO_FIELD = "django.db.models.AutoField"
```

`boxes/__init__.py`:

```py
```

`boxes/apps.py`:

```py
from django.apps import AppConfig

class BoxesConfig(AppConfig):
    name = "boxes"
    default_auto_field = "boxes.fields.NoneAsZeroAutoField"
```

`boxes/fields.py`:

```py
from django.db import models

class NoneAsZeroAutoField(models.BigAutoField):
    def get_prep_value(self, value: object) -> object:
        return 0 if value is None else super().get_prep_value(value)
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

class Annex(Shelf):
    pass

Shelf.objects.filter(id=None, pk__exact=None)  # ok
Shelf.objects.filter(id__gt="1")  # ok
Box.objects.filter(id__gt=None, pk__lt=None)  # ok

# error: [invalid-field-lookup] "Value for `id__gt` has type `None`, but `Shelf` refuses `None` for it"
Shelf.objects.filter(id__gt=None)
# error: [invalid-field-lookup] "Value for `pk__gt` has type `None`, but `Shelf` refuses `None` for it"
Shelf.objects.filter(pk__gt=None)
# error: [invalid-field-lookup] "Value for `id__lte` has type `None`, but `Annex` refuses `None` for it"
Annex.objects.filter(id__lte=None)
# error: [invalid-field-lookup] "Value for `shelf_ptr__id__gt` has type `None`, but `Annex` refuses `None` for it"
Annex.objects.filter(shelf_ptr__id__gt=None)
```

## The value of an `in` or `range` lookup

django's `in` and `range` lookups iterate their value, unless it is an expression django resolves,
such as an `F()` or a queryset, and raise a `TypeError` for a value that is neither:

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
    pages = models.IntegerField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

def pick(count: int | None, counts: list[int]):
    Book.objects.filter(pages__in=[1, 2])  # ok
    Book.objects.filter(pages__in=counts)  # ok
    Book.objects.filter(pages__range=(1, 5))  # ok
    Book.objects.filter(pages__in=models.F("pages"))  # ok
    Book.objects.filter(author__in=Author.objects.all())  # ok

    # error: [invalid-field-lookup] "Value for `pages__in` has type `Literal[5]`, but `Book` expects an iterable or an expression"
    Book.objects.filter(pages__in=5)
    # error: [invalid-field-lookup] "Value for `pages__range` has type `Literal[5]`, but `Book` expects an iterable or an expression"
    Book.objects.filter(pages__range=5)
    # error: [invalid-field-lookup] "Value for `pages__in` has type `int | None`, but `Book` expects an iterable or an expression"
    Book.objects.exclude(pages__in=count)
    # error: [invalid-field-lookup] "Value for `author__in` has type `Literal[5]`, but `Book` expects an iterable or an expression"
    Book.objects.filter(author__in=5)
```

## The value of a lookup on a `UUIDField`

django prepares a lookup's value with the field's `to_python`, and a `UUIDField`'s reads an `int` as
`UUID(int=...)`, which its `__set__` doesn't take. so does a subclass, through `pk` as well, unless
it overrides how the value is prepared:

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
import uuid
from typing import override

from django.db import models

class Token(models.Model):
    uid = models.UUIDField(primary_key=True, default=uuid.uuid4)

class Grant(models.Model):
    token = models.ForeignKey(Token, on_delete=models.CASCADE)

class PlainUUIDField(models.UUIDField):
    pass

class TextUUIDField(models.UUIDField):
    @override
    def to_python(self, value: str | uuid.UUID) -> uuid.UUID:
        return uuid.UUID(str(value))

class Device(models.Model):
    serial = PlainUUIDField()
    code = TextUUIDField()

Token.objects.filter(pk=1)  # ok
Token.objects.filter(uid__gt=1)  # ok
Grant.objects.filter(token__pk=1)  # ok
Token.objects.filter(uid=uuid.uuid4())  # ok
Device.objects.filter(serial=1)  # ok

# error: [invalid-field-lookup] "Value for `uid` has type `float`, but `Token` expects `str | UUID | Combinable | int | None`"
Token.objects.filter(uid=1.5)
# error: [invalid-field-lookup] "Value for `code` has type `Literal[1]`, but `Device` expects `str | UUID | Combinable | None`"
Device.objects.filter(code=1)
```

## The value of a lookup on a field that converts it

django prepares the value of a lookup with the field's `get_prep_value`, which converts it as the
field's `to_python` does, and that takes values the field's `__set__` doesn't: a `BooleanField`
takes `1`, `0` and the strings `"t"`, `"True"`, `"1"`, `"f"`, `"False"` and `"0"`, a `CharField`, a
`TextField` and a `FilePathField` make a string of any value, and an `IntegerField` and a
`FloatField` make a number of anything `int()` or `float()` takes. so does a subclass, unless it
overrides how the value is prepared:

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
import datetime
import decimal
from typing import override

from django.db import models

class StrictBooleanField(models.BooleanField):
    @override
    def get_prep_value(self, value: bool) -> bool:
        if not isinstance(value, bool):
            raise TypeError(value)
        return value

class Flag(models.Model):
    on = models.BooleanField(default=False)
    strict = StrictBooleanField(default=False)
    note = models.TextField()
    email = models.EmailField()
    count = models.IntegerField()
    ratio = models.FloatField()

Flag.objects.filter(on=1)  # ok
Flag.objects.filter(on="f")  # ok
Flag.objects.filter(note=1)  # ok
Flag.objects.filter(email__gt=datetime.date(2020, 1, 1))  # ok
Flag.objects.filter(count=decimal.Decimal("1.5"))  # ok
Flag.objects.filter(ratio=decimal.Decimal("1.5"))  # ok
Flag.objects.filter(count=b"12")  # ok

# error: [invalid-field-lookup] "Value for `on` has type `Literal[2]`, but `Flag` expects `bool | Combinable | Literal[0, 1, "t", "True", "1", ... omitted 3 literals] | None`"
Flag.objects.filter(on=2)
# error: [invalid-field-lookup] "Value for `strict` has type `Literal[1]`, but `Flag` expects `bool | Combinable | None`"
Flag.objects.filter(strict=1)
# error: [invalid-field-lookup] "Value for `count` has type `date`, but `Flag` expects `SupportsInt | Buffer | str | ... omitted 4 union elements`"
Flag.objects.filter(count=datetime.date(2020, 1, 1))
```

## The value of a `contains` lookup on a `JSONField`

`JSONField` registers lookups of its own for `contains` and `contained_by`, which take a json value
and prepare it as the field prepares its own, where the `contains` of other fields matches a string
django makes of any value with `str()`:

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

class Doc(models.Model):
    data = models.JSONField()
    title = models.CharField(max_length=10)

Doc.objects.filter(data__contains={"a": 1})  # ok
Doc.objects.filter(data__contains=[1, 2])  # ok
Doc.objects.filter(data__contained_by={"a": 1})  # ok
Doc.objects.filter(title__contains="a")  # ok
Doc.objects.filter(title__contains=1)  # ok
```

## A negative index of a queryset

django's `QuerySet.__getitem__` raises `ValueError` for a negative index, and for a slice with a
negative start or stop. a negative step is read from the rows django has fetched, and a queryset
class with a `__getitem__` of its own is left alone:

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

class Book(models.Model):
    pages = models.IntegerField()

class PageQuerySet(models.QuerySet["Book"]):
    def __getitem__(self, index): ...  # error: [lost-keyword-for-regular-parameter]

def read(books: models.QuerySet[Book], pages: PageQuerySet, index: int):
    books[0]  # ok
    books[1:3]  # ok
    books[::-1]  # ok
    books[index]  # ok
    pages[-1]  # ok

    books[-1]  # error: [negative-queryset-index] "Negative indexing is not supported by django's `QuerySet`"
    books[-2:]  # error: [negative-queryset-index]
    Book.objects.filter(pages=1)[:-1]  # error: [negative-queryset-index]
```

## A change to a sliced queryset

a slice with a limit or an offset sets the limits of the queryset it gives, and every queryset
cloned from it keeps them. django raises `TypeError` for a method that changes such a query:
`filter()`, `exclude()` and `get()` given a lookup, and `delete()`, `update()`, `order_by()`,
`distinct()`, `extra()`, `earliest()`, `latest()`, `in_bulk()` and `last()`. `union()`,
`intersection()` and `difference()` clear the limits, and `&` and `|` may give the other queryset:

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

class Book(models.Model):
    title = models.CharField(max_length=10)

def read(start: int):
    page = Book.objects.all()[:5]
    reveal_type(page)  # revealed: QuerySet[Book, Book] & DjangoSlicedQuery

    page.filter()  # ok
    page.count()  # ok
    page.values("title")  # ok
    Book.objects.all()[0:].filter(title="x")  # ok
    Book.objects.all()[start:].filter(title="x")  # ok
    (page | Book.objects.all()).filter(title="x")  # ok

    # error: [sliced-queryset-change] "django raises `TypeError` for `filter()` once a slice of the queryset has been taken"
    page.filter(title="x")
    # error: [sliced-queryset-change] "django raises `TypeError` for `delete()` once a slice of the queryset has been taken"
    page.delete()
    # error: [sliced-queryset-change] "django raises `TypeError` for `order_by()` once a slice of the queryset has been taken"
    page.all().order_by("title")
    # error: [sliced-queryset-change] "django raises `TypeError` for `exclude()` once a slice of the queryset has been taken"
    Book.objects.all()[1:].exclude(title="x")
```

## `update()` keywords

`update()` reads each keyword with `Options.get_field`, which knows no `pk`, and raises a
`FieldError` for a field that isn't concrete: a many-to-many field or a reverse relation. Its values
are checked as `create()`'s are, and a query expression is a value every field takes.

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
from django.db import models
from django.db.models import F, Value
from django.db.models.functions import Concat, Now

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    published = models.DateTimeField(null=True)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    readers = models.ManyToManyField(Author, related_name="read")

Book.objects.update(title=Concat(F("title"), Value("!")), published=Now(), author_id=1)  # ok
Book.objects.filter(title="x").update(published=None)  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.update(titel="x")

# error: [invalid-field-lookup] "`readers` of model `Book` is not a concrete field, which `update` can't set"
Book.objects.update(readers=None)

# error: [invalid-field-lookup] "`book` of model `Author` is not a concrete field, which `update` can't set"
Author.objects.update(book=None)
```

## Lookups given as an unpacked dict

a dict display unpacked into the keywords of `filter()` gives its keys as lookups, which django
resolves as it does a keyword:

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
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

Book.objects.filter(**{"title__icontains": "x", "author__name": "y"})  # ok
Book.objects.get_or_create(**{"title": "x", "defaults": {}})  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.filter(**{"titel": "x"})

# error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author__nme`)"
Book.objects.exclude(**{"author__nme": "x"})
```

## Lookups inside `Q` objects

`filter()`, `exclude()` and `get()` take `Q` objects positionally, and django resolves a `Q`'s
keywords against the model as it does the call's own, through the `Q`s it is given and the `&`, `|`,
`^` and `~` that combine them:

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
from django.db.models import Count, Q

class Book(models.Model):
    title = models.CharField(max_length=100)
    pages = models.IntegerField()

Book.objects.filter(Q(title="x") | ~Q(pages__in=[1, 2]))  # ok
Book.objects.filter(Q(title="x", _connector=Q.OR, _negated=True))  # ok
Book.objects.annotate(n=Count("id")).filter(Q(n__gt=1))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.filter(Q(titel="x"))

# error: [invalid-field-lookup] "Value for `pages__in` has type `Literal[5]`, but `Book` expects an iterable or an expression"
Book.objects.filter(Q(pages__in=5))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.exclude(Q(title="x") | Q(titel="y"))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.get(~Q(Q(titel="x"), pages=1))
```

## Lookups inside a `Q` that `annotate()` adds

a `Q` given to `annotate()` or `alias()` as the expression it adds resolves its keywords against the
model too, and against the names added before it, those of the call's earlier keywords included:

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
from django.db.models import Count, Q

class Book(models.Model):
    title = models.CharField(max_length=100)
    pages = models.IntegerField()

Book.objects.annotate(short=Q(pages__lt=100) | ~Q(title="x"))  # ok
Book.objects.alias(short=Q(pages__lt=100))  # ok
Book.objects.annotate(short=Q(pages__lt=100), tiny=Q(short=True))  # ok
Book.objects.annotate(n=Count("id")).annotate(many=Q(n__gt=1))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.annotate(short=Q(pages__lt=100) | ~Q(titel="x"))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.alias(short=Q(titel="x"))

# error: [invalid-field-lookup] "Model `Book` has no field `short`"
Book.objects.annotate(tiny=Q(short=True), short=Q(pages__lt=100))

# a positional argument adds an expression under its default alias, which isn't read, so a `Q`
# after one may name it and is left alone
Book.objects.annotate(Count("id"), many=Q(id__count__gt=1))  # ok
```

## Lookups inside the `Q`s an expression holds

django resolves an expression against the query it is given to, and with it the `Q`s the expression
holds: an aggregate's `filter`, the condition of a `When`, and the arguments of the functions and
the arithmetic around them. a `When` reads its keywords as a `Q`'s:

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
from django.db import models
from django.db.models import Case, Count, F, Func, Q, Value, When
from django.db.models.functions import Coalesce

class Book(models.Model):
    title = models.CharField(max_length=100)
    pages = models.IntegerField()

Book.objects.annotate(n=Count("id", filter=Q(pages__lt=100)))  # ok
Book.objects.annotate(n=Coalesce(Count("id", filter=Q(pages__lt=100)), 0) + 1)  # ok
Book.objects.aggregate(n=Count("id", filter=Q(pages__lt=100)))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `pags` (in lookup `pags__lt`)"
Book.objects.annotate(n=Count("id", filter=Q(pags__lt=100)))

# error: [invalid-field-lookup] "Model `Book` has no field `pags` (in lookup `pags__lt`)"
Book.objects.annotate(n=Coalesce(Count("id", filter=Q(pags__lt=100)), 0) + 1)

# error: [invalid-field-lookup] "Model `Book` has no field `pags` (in lookup `pags__lt`)"
Book.objects.aggregate(n=Count("id", filter=Q(pags__lt=100)))

# a `When`'s condition, whether a `Q` or its keywords, resolves wherever the `Case` holding it does
Book.objects.annotate(short=Case(When(Q(pages__lt=100), then=Value(1)), default=Value(0)))  # ok
Book.objects.update(title=Case(When(pages__lt=100, then=Value("short")), default=F("title")))  # ok
Book.objects.order_by(Case(When(title="x", then=0), default=1))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `pags` (in lookup `pags__lt`)"
Book.objects.annotate(short=Case(When(Q(pags__lt=100), then=Value(1)), default=Value(0)))

# error: [invalid-field-lookup] "Model `Book` has no field `pags` (in lookup `pags__lt`)"
Book.objects.update(title=Case(When(pags__lt=100, then=Value("short")), default=F("title")))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.order_by(Case(When(titel="x", then=0), default=1))

# `aggregate()` resolves its expressions against the names the chain added, and those of its
# earlier keywords, as `annotate()` does
Book.objects.annotate(n=Count("id")).aggregate(m=Count("id", filter=Q(n__gt=1)))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `n` (in lookup `n__gt`)"
Book.objects.aggregate(m=Count("id", filter=Q(n__gt=1)))

# an expression class that overrides `__init__` outside django may read its arguments in any way,
# so the `Q`s given to one are left alone
class Flag(Func):
    template = "%(expressions)s"

    def __init__(self, condition: Q) -> None:
        super().__init__(Value(True))

Book.objects.annotate(f=Flag(Q(pags=1)))  # ok
```

## Field names an `F()` expression reads

an `F()` given to a queryset method names a field of the query's model, or a name the query adds,
and django raises a `FieldError` for one it can't resolve as it builds the query:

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
from django.db.models import F, OuterRef, Subquery

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    note = models.TextField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

Book.objects.filter(note=F("title"))  # ok
Book.objects.filter(note=F("author__name"))  # ok
Book.objects.order_by(F("title").desc())  # ok
Book.objects.update(note=F("title"))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.filter(note=F("titel"))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.order_by(F("titel").desc())

# error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author__nme`)"
Book.objects.annotate(who=F("author__nme"))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.update(note=F("titel"))
```

a name the call or the chain before it adds resolves before the model's fields, and an `OuterRef()`
names a field of the query outside the subquery it is written in:

`added.py`:

```py
from django.db.models import F, OuterRef, Subquery

from mdtest_snippet import Author, Book

Book.objects.annotate(shout=F("title"), echo=F("shout"))  # ok
Book.objects.alias(heading=F("title")).filter(note=F("heading"))  # ok
Book.objects.filter(title__in=Subquery(Author.objects.filter(name=OuterRef("title")).values("name")))  # ok

# error: [invalid-field-lookup] "Model `Author` has no field `titel`"
Book.objects.filter(title__in=Subquery(Author.objects.filter(name=F("titel")).values("name")))
```

so the name of an `OuterRef()` is read against the query whose method is given the subquery, with
the names that query adds, and an `OuterRef()` of an `OuterRef()` against the query outside that
one. a subquery no query is seen to be given to reads a query that can't be told, and is left alone:

`outer.py`:

```py
from django.db.models import Exists, OuterRef, Subquery
from django.db.models.functions import Lower

from mdtest_snippet import Author, Book

Author.objects.annotate(wrote=Exists(Book.objects.filter(author=OuterRef("pk"))))  # ok
Author.objects.annotate(lowered=Lower("name")).filter(Exists(Book.objects.filter(title=OuterRef("lowered"))))  # ok
Author.objects.filter(
    Exists(Book.objects.filter(Exists(Author.objects.filter(name=OuterRef("title"), pk=OuterRef(OuterRef("pk"))))))
)  # ok

def unread():
    first = Subquery(Book.objects.filter(title=OuterRef("nme")).values("title")[:1])  # ok
    return Author.objects.annotate(first=first)

# error: [invalid-field-lookup] "Model `Author` has no field `nme`"
Author.objects.annotate(first=Subquery(Book.objects.filter(title=OuterRef("nme")).values("title")[:1]))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.filter(title__in=Subquery(Author.objects.filter(name=OuterRef("titel")).values("name")))

# error: [invalid-field-lookup] "Model `Author` has no field `nme`"
Author.objects.filter(Exists(Book.objects.filter(Exists(Author.objects.filter(pk=OuterRef(OuterRef("nme")))))))
```

`annotate()`, `alias()` and `values()` add their keywords one by one, so an `F()` reads only the
names of the keywords before its own. the keywords of the other methods are lookups and assignments,
which add no name:

`own_keywords.py`:

```py
from django.db.models import F

from mdtest_snippet import Book

Book.objects.annotate(shout=F("title"), echo=F("shout"))  # ok
Book.objects.annotate(**{"shout": F("title"), "echo": F("shout")})  # ok
Book.objects.update(note=F("note"))  # ok
Book.objects.filter(author=F("author"))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `shout`"
Book.objects.annotate(echo=F("shout"), shout=F("title"))

# error: [invalid-field-lookup] "Model `Book` has no field `shout`"
Book.objects.values(echo=F("shout"), shout=F("title"))

# error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author__nme`)"
Book.objects.filter(author=F("author__nme"))

# error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author__nme`)"
Book.objects.update(author=F("author__nme"))
```

a dict that isn't written out may add any name, which an `F()` after it may read:

`unpacked.py`:

```py
from django.db.models import F

from mdtest_snippet import Book

def annotate(added: dict[str, F]):
    return Book.objects.annotate(**added, echo=F("shout"))  # ok
```

an aggregate given its source as a string reads it as an `F()`, which `Func` makes of it, in
`aggregate()` as in `annotate()`. `Count("*")` counts every row, and names no field:

`aggregate_sources.py`:

```py
from django.db.models import Count, Max, Sum

from mdtest_snippet import Author, Book

Author.objects.aggregate(Max("name"), total=Count("book"))  # ok
Author.objects.aggregate(rows=Count("*"), ids=Sum("book__author__id"))  # ok
Book.objects.annotate(n=Count("id")).aggregate(Max("n"))  # ok
Book.objects.annotate(longest=Max("author__name"))  # ok

# error: [invalid-field-lookup] "Model `Author` has no field `nme`"
Author.objects.aggregate(Max("nme"))

# error: [invalid-field-lookup] "Model `Book` has no field `pagez` (in lookup `book__pagez`)"
Author.objects.aggregate(total=Sum("book__pagez"))

# error: [invalid-field-lookup] "Model `Author` has no field `nme`"
Author.objects.aggregate(n=Count(expression="nme"))

# error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author__nme`)"
Book.objects.annotate(longest=Max("author__nme"))
```

a database function reads the strings it is given positionally as `F()`s as well, and so do django's
functions whose own constructor hands them on to `Func`'s: each of them for `Coalesce`, the first,
`expression`, for `Collate`, whose collation names no field. a function of the project's that makes
its source expressions itself reads its arguments its own way, and is left alone:

`functions.py`:

```py
from django.db.models import Func, Value
from django.db.models.functions import Coalesce, Collate, Lower

from mdtest_snippet import Author, Book

class Shout(Lower):
    pass

class Pick(Func):
    function = "LOWER"

    def __init__(self, name: str) -> None:
        super().__init__(Value(name))

Book.objects.annotate(lowered=Lower("title"), first=Coalesce("note", "author__name"))  # ok
Book.objects.annotate(shout=Lower("title")).order_by(Lower("shout"))  # ok
Author.objects.annotate(lowered=Lower("book__title"))  # ok
Book.objects.annotate(collated=Collate("title", "nocase"))  # ok
Book.objects.annotate(picked=Pick("titel"))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.annotate(lowered=Lower("titel"))

# error: [invalid-field-lookup] "Model `Author` has no field `nme` (in lookup `author__nme`)"
Book.objects.order_by(Lower("author__nme").desc())

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.annotate(first=Coalesce("note", "titel"))

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.annotate(shout=Shout("titel"))
```

a `Window` reads its `partition_by` and `order_by` as `F()`s, each a string or a list or tuple of
them, and an `order_by` string starting with `-` orders by the rest descending:

`window.py`:

```py
from django.db.models import F, Window
from django.db.models.functions import RowNumber

from mdtest_snippet import Book

Book.objects.annotate(row=Window(RowNumber(), partition_by="author", order_by=["-title", F("note")]))  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.annotate(row=Window(RowNumber(), order_by="-titel"))

# error: [invalid-field-lookup] "Model `Book` has no field `authr`"
Book.objects.annotate(row=Window(RowNumber(), partition_by=("title", "authr")))
```

## Field names given to `bulk_update()`, `save()` and `refresh_from_db()`

`bulk_update()` reads each of its field names with `Options.get_field` and raises for one that isn't
concrete, and `save(update_fields=...)` raises a `ValueError` for any name but a concrete,
non-primary-key field's name or attname. `refresh_from_db(fields=...)` drops a name of a prefetched
relation, refuses a `__` path, and hands the rest to `only()`.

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
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    readers = models.ManyToManyField(Author, related_name="read")

book = Book.objects.get(pk=1)
Book.objects.bulk_update([book], ["title", "author_id"])  # ok
book.save(update_fields=["title", "author"])  # ok
book.refresh_from_db(fields=["title", "readers"])  # ok

# error: [invalid-field-lookup] "`readers` of model `Book` is not a concrete field, which `bulk_update` can't set"
Book.objects.bulk_update([book], fields=["readers"])

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `save`)"
book.save(update_fields=["titel"])

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `refresh_from_db`)"
book.refresh_from_db(fields=["titel"])
```

## Field names given to `bulk_create()`, `in_bulk()` and `dates()`

`bulk_create()` reads its `update_fields` and `unique_fields` with `Options.get_field` once it has
rows to create, and raises for one that isn't concrete. `in_bulk()` reads its `field_name` the same
way, and `dates()` and `datetimes()` read their field as an `F()` does, through relations, and
refuse one they can't truncate: `dates()` takes a date or datetime field, `datetimes()` a datetime
field.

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
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    born = models.DateTimeField()

class Book(models.Model):
    title = models.CharField(max_length=100)
    published = models.DateField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    readers = models.ManyToManyField(Author, related_name="read")
```

`bulk.py`:

```py
from main import Book

def _(books: list[Book]):
    Book.objects.bulk_create(books, update_conflicts=True, update_fields=["title"], unique_fields=["pk"])  # ok
    Book.objects.bulk_create([], update_conflicts=True, update_fields=["titel"])  # ok

    # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `update_fields`)"
    Book.objects.bulk_create(books, update_conflicts=True, update_fields=["titel"], unique_fields=["pk"])

    # error: [invalid-field-lookup] "`readers` of model `Book` is not a concrete field, which `unique_fields` can't name"
    Book.objects.bulk_create(books, update_conflicts=True, update_fields=["title"], unique_fields=["readers"])
```

`in_bulk.py`:

```py
from main import Book

Book.objects.in_bulk([1], field_name="pk")  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `field_name`)"
Book.objects.in_bulk(["x"], field_name="titel")
```

`dates.py`:

```py
from main import Book

Book.objects.dates("published", "year")  # ok
Book.objects.dates("author__born", "month")  # ok
Book.objects.datetimes("author__born", "hour")  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `publishd` (in `dates`)"
Book.objects.dates("publishd", "year")

# error: [invalid-field-lookup] "`title` of model `Book` is not a date field, which `dates` truncates"
Book.objects.dates("title", "year")

# error: [invalid-field-lookup] "`published` of model `Book` is not a datetime field, which `datetimes` truncates"
Book.objects.datetimes("published", "day")
```

## Relation paths of `select_related` and `prefetch_related`

`select_related()` follows forward foreign keys and one-to-one fields and the one-to-one relations
declared to the model, and raises a `FieldError` for any other name once the queryset runs.
`prefetch_related()` follows attributes of the model's class, and raises an `AttributeError` for one
the model doesn't have once the queryset fetches a row.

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
from django.db import models
from django.db.models import Prefetch

class Author(models.Model):
    name = models.CharField(max_length=100)

class Profile(models.Model):
    author = models.OneToOneField(Author, on_delete=models.CASCADE)

class Tag(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    tags = models.ManyToManyField(Tag)

class Review(models.Model):
    book = models.ForeignKey(Book, on_delete=models.CASCADE)

Review.objects.select_related("book__author__profile")  # ok
Author.objects.select_related("profile")  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `athor` (in `select_related`)"
Book.objects.filter(title="x").select_related("athor")

# error: [invalid-field-lookup] "`title` of model `Book` is not a foreign key or a one-to-one field (in `select_related` path `book__title`)"
Review.objects.select_related("book__title")

Book.objects.prefetch_related("tags", "review_set", Prefetch("author"))  # ok
Author.objects.prefetch_related("book_set__tags")  # ok

# error: [invalid-field-lookup] "Model `Book` has no attribute `tgs` (in `prefetch_related`)"
Book.objects.prefetch_related("tgs")

# a related manager may hand back a queryset an earlier prefetch made, lookups and all
Book().tags.prefetch_related("nope")  # ok
```

## `prefetch_related` through a manager made from a queryset

a manager `as_manager()` or `from_queryset()` makes hands out a queryset of the class it was made
from, made by `BaseManager.get_queryset` with no lookups to prefetch yet, so its
`prefetch_related()` is read as a default manager's is. a queryset class whose `__init__` is the
project's may start with lookups already, and a queryset of its own may carry those an earlier call
added, so neither is read:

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
from typing import Any

from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class ItemQuerySet(models.QuerySet["Item"]):
    pass

class PrefetchingQuerySet(models.QuerySet["Item"]):
    def __init__(self, model: Any = None, query: Any = None, using: Any = None, hints: Any = None) -> None:
        super().__init__(model, query, using, hints)
        self._prefetch_related_lookups = (models.Prefetch("shelf", to_attr="shelved"),)

class Item(models.Model):
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)

    objects = ItemQuerySet.as_manager()
    made = models.Manager.from_queryset(ItemQuerySet)()
    prefetching = PrefetchingQuerySet.as_manager()

Item.objects.prefetch_related("shelf")  # ok
Item.prefetching.prefetch_related("shelved")  # ok
Item.prefetching.all().prefetch_related("shelved")  # ok

# error: [invalid-field-lookup] "Model `Item` has no attribute `shelff` (in `prefetch_related`)"
Item.objects.prefetch_related("shelff")
# error: [invalid-field-lookup] "Model `Item` has no attribute `shelff` (in `prefetch_related`)"
Item.made.prefetch_related("shelff")
```

`BaseManager.all()` returns what `get_queryset()` does, so the queryset a manager's `all()` returns
is read as the manager's own is. one any other method returns may carry lookups an earlier call
added:

```py
from django.db.models import Prefetch
from main import Item

# error: [invalid-field-lookup] "Model `Item` has no attribute `shelff` (in `prefetch_related`)"
Item.objects.all().prefetch_related("shelff")
# error: [invalid-field-lookup] "Model `Item` has no attribute `shelff` (in `prefetch_related`)"
Item.made.all().prefetch_related("shelff")
Item.objects.prefetch_related(Prefetch("shelf", to_attr="shelved")).prefetch_related("shelved")  # ok
```

## A queryset method the project overrides

The names given to a queryset method are checked only where the method called is django's own. A
queryset class may override `order_by()` and read its arguments in any way, so a call of that method
is left alone, through the queryset and through each manager that hands the queryset out.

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
from typing import Any, Self

from django.db import models

class PostQuerySet(models.QuerySet["Post"]):
    def order_by(self, *aliases: Any) -> Self:
        return super().order_by(*[{"newest": "-title"}.get(alias, alias) for alias in aliases])

    def titled(self) -> Self:
        return self.exclude(title="")

class PostManager(models.Manager["Post"]):
    def get_queryset(self) -> PostQuerySet:
        return PostQuerySet(self.model, using=self._db)

class Author(models.Model):
    name = models.CharField(max_length=100)

class Post(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    objects = PostManager()
    made_from_queryset = models.Manager.from_queryset(PostQuerySet)()
    made_as_manager = PostQuerySet.as_manager()
    plain = models.Manager()

class Comment(models.Model):
    post = models.ForeignKey(Post, on_delete=models.CASCADE)
```

`PostQuerySet` overrides `order_by()` and inherits `filter()`:

`queryset.py`:

```py
from main import Post, PostQuerySet

PostQuerySet(Post).order_by("newest")  # ok
PostQuerySet(Post).titled().order_by("newest")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
PostQuerySet(Post).filter(titel="x")
```

A manager's method calls the method of that name on what its `get_queryset()` returns. A manager
made by `from_queryset()` or `as_manager()` returns the queryset class it was made from:

`manager.py`:

```py
from main import Post

Post.objects.order_by("newest")  # ok
Post.made_from_queryset.order_by("newest")  # ok
Post.made_as_manager.order_by("newest")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
Post.objects.filter(titel="x")
# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
Post.made_from_queryset.filter(titel="x")
# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
Post.made_as_manager.filter(titel="x")

# error: [invalid-field-lookup] "Model `Post` has no field `newest`"
Post.plain.order_by("newest")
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
own type with `DjangoQueryNames`, which holds the names of the expressions the chain added, the
names of its filtered relations, and the attributes its rows have beside the model's fields.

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
from typing import Self

from django.db import models
from django.db.models import Count

class PostQuerySet(models.QuerySet["Post"]):
    def titled(self) -> Self:
        return self.exclude(title="")

    def counted(self):
        return self.annotate(n=Count("tags"))

class Tag(models.Model):
    name = models.CharField(max_length=100)

class Author(models.Model):
    name = models.CharField(max_length=100)

class Post(models.Model):
    title = models.CharField(max_length=100)
    pages = models.IntegerField(default=0)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    tags = models.ManyToManyField(Tag)

    objects = models.Manager()
    posts = PostQuerySet.as_manager()
```

A lookup, an ordering and a `values()` column resolve a name `annotate()` added before the model's
fields. The names are closed where each call wrote them out: another name is still one the model
must have. `only()`, `update()` and `create()` read the model's fields alone, so django refuses an
added name there.

`annotate.py`:

```py
from django.db.models import Count
from main import Post

counted = Post.objects.annotate(n=Count("tags"))
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Literal["n"], Never, Never, <Protocol with members 'n'>]
reveal_type(counted)

counted.order_by("n", "-n", "title")  # ok
counted.filter(n__gt=1)  # ok
counted.values("n")  # ok
counted.values_list("n", flat=True)  # ok
counted.latest("n")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
counted.order_by("titel")
# error: [invalid-field-lookup] "Model `Post` has no field `m`"
counted.filter(m=1)
# error: [invalid-field-lookup] "Model `Post` has no field `n`"
counted.only("n")
# error: [invalid-field-lookup] "Model `Post` has no field `n`"
counted.update(n=1)
# error: [invalid-field-lookup] "Model `Post` has no field `n`"
counted.create(n=1)
```

Each call adds to the names the chain has. A row keeps the types of its model's attributes, and
`values()` the types of the columns it names:

`rows.py`:

```py
from django.db.models import Count, F
from main import Post

counted = Post.objects.annotate(n=Count("tags"))
twice = counted.filter(title="x").annotate(m=F("title"))
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Literal["n", "m"], Never, Never, <Protocol with members 'm', 'n'>]
reveal_type(twice)
twice.filter(n=1, m="x")  # ok

# a name may hold `__`, which a lookup resolves before the relation it starts with
Post.objects.annotate(tags__n=Count("tags")).filter(tags__n__gt=1).order_by("tags__n")  # ok
# error: [invalid-field-lookup] "Model `Tag` has no field `m`"
Post.objects.annotate(tags__n=Count("tags")).order_by("tags__m")

for post in counted:
    reveal_type(post.title)  # revealed: str

# revealed: QuerySet[Post, dict[str, str]] & DjangoQueryNames[Literal["n"], Never, Never, <Protocol with members 'n'>]
reveal_type(counted.values("title"))

(counted | Post.objects.all()).order_by("n")  # ok
counted.bulk_create([Post(title="x")])  # ok
```

A row has an attribute for each name `annotate()` added, which django sets on it as it reads the
row, whether a method gives the row, the queryset is iterated or indexed, or `in_bulk()` maps keys
to its rows:

`row_attributes.py`:

```py
from django.db.models import Count
from main import Post

counted = Post.objects.annotate(n=Count("tags"))
reveal_type(counted.get())  # revealed: Post & <Protocol with members 'n'>
reveal_type(counted.get().title)  # revealed: str

counted.get().n  # ok
counted.filter(title="x").order_by("n").latest("n").n  # ok
counted[0].n  # ok
[post.n for post in counted]  # ok
Post.objects.annotate(Count("tags")).get().tags__count  # ok
Post.posts.counted().get().n  # ok
counted.in_bulk()[1].n  # ok
counted.in_bulk([1], field_name="id")[1].n  # ok

async def rows() -> None:
    async for post in counted:
        post.n  # ok
    (await counted.aget()).n  # ok
    (await counted.ain_bulk())[1].n  # ok
```

The attribute is what django's resolution of the expression's `output_field` gives, where the code
makes that certain. `Count()` is an `int`, and `Sum()`, `Max()` and `Min()` read their source's
field, a path through relations included, and are `None` over no rows unless given a `default`.
`Avg()` is a `float` of an integer field. `Value()` follows its value, and `F()` the field it names
or what an earlier `annotate()` added under the name. Anything else is `Unknown`, as is an `F()` of
a path, which reads as `None` where a relation has no row:

`row_attribute_types.py`:

```py
from django.db.models import Avg, Count, F, Max, Sum, Value
from django.db.models.functions import Upper
from main import Author, Post

reveal_type(Post.objects.annotate(n=Count("tags")).get().n)  # revealed: int
reveal_type(Author.objects.annotate(total=Sum("post__pages")).get().total)  # revealed: int | None
reveal_type(Author.objects.annotate(total=Sum("post__pages", default=0)).get().total)  # revealed: int
reveal_type(Author.objects.annotate(mean=Avg("post__pages")).get().mean)  # revealed: float | None
reveal_type(Post.objects.annotate(longest=Max("tags__name")).get().longest)  # revealed: str | None
reveal_type(Post.objects.annotate(one=Value(1), label=Value("x")).get().one)  # revealed: int
reveal_type(Post.objects.annotate(heading=F("title")).get().heading)  # revealed: str

counted = Post.objects.annotate(n=Count("tags"))
reveal_type(counted.annotate(m=F("n")).get().m)  # revealed: int
reveal_type(Post.objects.annotate(name=F("author__name")).get().name)  # revealed: Unknown
reveal_type(Post.objects.annotate(loud=Upper("title")).get().loud)  # revealed: Unknown
```

A name `alias()` adds isn't selected, so a row has no attribute for it, nor for a name `annotate()`
added that `alias()` adds again. Nor does a `FilteredRelation` give a row an attribute, and a row
`create()` or `get_or_create()` makes is made rather than read, so it has its model's attributes
alone:

`row_attributes_absent.py`:

```py
from django.db.models import Count, FilteredRelation, Q
from main import Post

counted = Post.objects.annotate(n=Count("tags"))

# error: [missing-attribute] "Object of type `Post` has no attribute `n`"
Post.objects.get().n
# error: [missing-attribute] "Object of type `Post` has no attribute `n`"
Post.objects.alias(n=Count("tags")).get().n
# error: [missing-attribute] "Object of type `Post` has no attribute `n`"
counted.alias(n=Count("tags")).get().n
# error: [missing-attribute] "Object of type `Post` has no attribute `fa`"
Post.objects.annotate(fa=FilteredRelation("author", condition=Q(author__name="a"))).get().fa
# error: [missing-attribute] "Object of type `Post` has no attribute `n`"
counted.create(title="x").n
# error: [missing-attribute] "Object of type `Post` has no attribute `n`"
counted.get_or_create(title="x")[0].n
# error: [missing-attribute] "has no attribute `m`"
counted.get().m
# error: [missing-attribute] "has no attribute `m`"
counted.in_bulk()[1].m
```

A `Prefetch` given to `prefetch_related()` with a `to_attr` gives a row that attribute: a `list` of
the related rows for a relation a manager reads, and the related row or `None` for a forward one.
The related rows are the `Prefetch`'s queryset's, with the attributes it gives them. Django sets the
attribute on the objects a lookup ends at, so a lookup through a relation gives the row none, and
`prefetch_related(None)` clears the lookups:

`prefetch_to_attr.py`:

```py
from django.db.models import Count, Prefetch
from main import Author, Post

posted = Author.objects.prefetch_related(Prefetch("post_set", to_attr="posts"))
reveal_type(posted.get().posts)  # revealed: list[Post]
written = Post.objects.prefetch_related(Prefetch("author", to_attr="writer"))
reveal_type(written.get().writer)  # revealed: Author | None
labelled = Post.objects.prefetch_related(Prefetch("tags", to_attr="labels"))
reveal_type(labelled.get().labels)  # revealed: list[Tag]

counted = Post.objects.annotate(n=Count("tags"))
posted_counted = Author.objects.prefetch_related(Prefetch("post_set", queryset=counted, to_attr="posts"))
reveal_type(posted_counted.get().posts[0].n)  # revealed: int
posted.filter(name="a").get().posts  # ok

# error: [missing-attribute] "Object of type `Author` has no attribute `tagged`"
Author.objects.prefetch_related(Prefetch("post_set__tags", to_attr="tagged")).get().tagged
# error: [missing-attribute] "Object of type `Author` has no attribute `posts`"
posted.prefetch_related(None).get().posts
# error: [missing-attribute] "Object of type `Author` has no attribute `posts`"
Author.objects.prefetch_related("post_set").get().posts
# error: [missing-attribute] "Object of type `Author` has no attribute `posts`"
posted.create(name="a").posts
```

`alias()` and the keywords of `values()` add names as `annotate()` does, and `annotate()` adds them
to a queryset of `values()` rows:

`alias_and_values.py`:

```py
from django.db.models import Count
from django.db.models.functions import Lower
from main import Post

Post.objects.alias(n=Count("tags")).order_by("-n")  # ok
Post.objects.values(lowered=Lower("title")).order_by("lowered")  # ok
Post.objects.values("author").annotate(c=Count("id")).order_by("c")  # ok
Post.objects.annotate(n=Count("tags")).values("title").order_by("n")  # ok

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
Post.objects.annotate(n=Count("tags")).select_related("n")
```

A positional expression is named by its `default_alias`: an aggregate of one field, given by name or
as an `F()`, is named after the field and the aggregate's `name`, so `Count("tags")` adds
`tags__count` and `Sum(F("pages"))` adds `pages__sum`:

`default_alias.py`:

```py
from django.db.models import Count, F, Sum
from main import Post

named_by_expression = Post.objects.annotate(Count("tags"))
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Literal["tags__count"], Never, Never, <Protocol with members 'tags__count'>]
reveal_type(named_by_expression)
named_by_expression.order_by("tags__count")  # ok
Post.objects.annotate(Sum(F("pages"))).order_by("pages__sum")  # ok
Post.objects.alias(Count("author")).filter(author__count=1)  # ok

# error: [invalid-field-lookup] "Model `Author` has no field `nme`"
named_by_expression.order_by("author__nme")
# error: [invalid-field-lookup] "Model `Tag` has no field `total`"
named_by_expression.order_by("tags__total")
```

`default_alias` raises `TypeError` for an aggregate of anything but one named source expression, and
so does the method given it: `Count("*")` counts `Star()`, which has no name, and a `filter` is a
source expression beside the field. A keyword names the aggregate instead:

`unnamed.py`:

```py
from django.db.models import Count, Q, Sum
from main import Post

def f(condition: Q | None):
    Post.objects.annotate(rows=Count("*"))  # ok
    Post.objects.annotate(Count("tags", filter=None))  # ok
    # snapshot: unnamed-aggregate
    Post.objects.annotate(Count("*"))
    # error: [unnamed-aggregate] "`alias()` raises `TypeError` for an aggregate it can't name"
    Post.objects.alias(Count("*"))
    # error: [unnamed-aggregate] "`aggregate()` raises `TypeError` for an aggregate it can't name"
    Post.objects.aggregate(Sum("pages", filter=Q(pages__gt=1)))

    # a `filter` that may be `None` may leave one source expression
    Post.objects.annotate(Count("tags", filter=condition))
```

```snapshot
error[unnamed-aggregate]: `annotate()` raises `TypeError` for an aggregate it can't name
 --> src/unnamed.py:8:27
  |
8 |     Post.objects.annotate(Count("*"))
  |                           ^^^^^^^^^^
info: django names an aggregate after the field it aggregates, and `Count("*")` aggregates none
help: give it a name as a keyword argument, as `annotate(name=...)`
```

`annotate()` and `alias()` raise `ValueError` for a keyword argument given the name a positional
aggregate is given, while `aggregate()` puts the positional aggregate in the keyword's place. A
positional aggregate `default_alias` can't name raises first:

`default_alias_clash.py`:

```py
from django.db.models import Count, Max
from main import Post

Post.objects.annotate(Count("tags"), n=Count("tags"))  # ok
Post.objects.aggregate(Max("pages"), pages__max=Count("tags"))  # ok
# snapshot: unnamed-aggregate
Post.objects.annotate(Count("tags"), tags__count=Count("tags"))
# error: [unnamed-aggregate] "`alias()` raises `ValueError` for a keyword argument given the name django gives a positional aggregate"
Post.objects.alias(Max("pages"), Count("tags"), tags__count=Max("pages"))
# error: [unnamed-aggregate] "`annotate()` raises `TypeError` for an aggregate it can't name"
Post.objects.annotate(Count("*"), Count("tags"), tags__count=Count("tags"))
```

```snapshot
error[unnamed-aggregate]: `annotate()` raises `ValueError` for a keyword argument given the name django gives a positional aggregate
 --> src/default_alias_clash.py:7:38
  |
7 | Post.objects.annotate(Count("tags"), tags__count=Count("tags"))
  |                       -------------  ^^^^^^^^^^^^^^^^^^^^^^^^^
  |                       |
  |                       django names this `tags__count`
help: give the aggregate a name of its own as a keyword
```

An expression made in place has a `name` only where its class gives it one, as `F()` does. The
arithmetic of expressions makes a `CombinedExpression`, and a function such as `Lower()` and a
`Value()` have none either, so `default_alias` raises for an aggregate of them:

`nameless_source.py`:

```py
from django.db.models import F, Func, Max, Sum, Value
from django.db.models.functions import Lower
from main import Post

class Absolute(Func):
    function = "ABS"
    name = "absolute"

Post.objects.annotate(Sum(F("pages")))  # ok
Post.objects.annotate(total=Sum(F("pages") + 1))  # ok
Post.objects.annotate(Sum(Absolute("pages"))).order_by("absolute__sum")  # ok
# snapshot: unnamed-aggregate
Post.objects.annotate(Sum(F("pages") + 1))
# error: [unnamed-aggregate] "`aggregate()` raises `TypeError` for an aggregate it can't name"
Post.objects.aggregate(Max(Lower("title")))
# error: [unnamed-aggregate] "`alias()` raises `TypeError` for an aggregate it can't name"
Post.objects.alias(Sum(-F("pages")))
# error: [unnamed-aggregate] "`annotate()` raises `TypeError` for an aggregate it can't name"
Post.objects.annotate(Sum(Value(1)))
```

```snapshot
error[unnamed-aggregate]: `annotate()` raises `TypeError` for an aggregate it can't name
  --> src/nameless_source.py:13:23
   |
13 | Post.objects.annotate(Sum(F("pages") + 1))
   |                       ^^^^^^^^^^^^^^^^^^^
info: django names an aggregate after the field it aggregates, and it aggregates a `CombinedExpression`, which has no name
help: give it a name as a keyword argument, as `annotate(name=...)`
```

A project's aggregate is named by the `name` it gives, and is left alone where it makes its name
otherwise. An aggregate `default_alias` can't name, such as `Count("*")`, which django refuses, and
the names of a `**` argument, which come from a mapping, leave a queryset with names that aren't
known, so a name or a path it is given isn't reported where the method reads added names. A method
reading the model alone still reports either:

`unknown_names.py`:

```py
from typing import Any

from django.db.models import Count, F
from main import Post
from typing_extensions import override

class Loud(Count):
    name = "Loud"

class Renamed(Count):
    @property
    @override
    def default_alias(self) -> str:
        return "renamed"

class Reparsed(Count):
    def _parse_expressions(self, *expressions: Any) -> list[Any]:
        return [F("pages")]

Post.objects.annotate(Loud("tags")).order_by("tags__loud")  # ok
Post.objects.annotate(Renamed("tags")).order_by("renamed")  # ok
# revealed: QuerySet[Post, Post] & DjangoQueryNames[str, Never, Never, object]
reveal_type(Post.objects.annotate(Reparsed("tags")))

# error: [invalid-field-lookup] "Model `Tag` has no field `count`"
Post.objects.annotate(Loud("tags")).order_by("tags__count")

def f(names: dict[str, Any]):
    named_by_mapping = Post.objects.annotate(**names)
    # revealed: QuerySet[Post, Post] & DjangoQueryNames[str, str, Never, object]
    reveal_type(named_by_mapping)
    named_by_mapping.filter(n=1)  # ok
    named_by_mapping.select_related("n")  # ok

    # error: [invalid-field-lookup] "Model `Post` has no field `total`"
    named_by_mapping.only("total")
```

The names follow a queryset through the methods of its own class, out of a method that adds them
where its return type is inferred, and through a related manager:

`queryset_class.py`:

```py
from django.db.models import Count
from main import Author, Post

counted = Post.posts.annotate(n=Count("tags")).titled()
# revealed: PostQuerySet & DjangoQueryNames[Literal["n"], Never, Never, <Protocol with members 'n'>]
reveal_type(counted)
counted.order_by("n")  # ok

Post.posts.counted().order_by("n")  # ok
Author().post_set.annotate(n=Count("tags")).order_by("n")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `nn`"
Post.posts.counted().order_by("nn")
# error: [invalid-field-lookup] "Model `Post` has no field `nn`"
Author().post_set.annotate(n=Count("tags")).order_by("nn")
```

`extra()` returns a queryset of its receiver's class, model and rows, as `all()` does, with the
names the chain added:

`extra.py`:

```py
from django.db.models import Count
from main import Post

reveal_type(Post.objects.extra(where=["pages > 1"]))  # revealed: QuerySet[Post, Post]
reveal_type(Post.posts.extra(where=["pages > 1"]))  # revealed: PostQuerySet
reveal_type(Post.objects.values("title").extra(where=["pages > 1"]))  # revealed: QuerySet[Post, dict[str, str]]
counted = Post.objects.annotate(n=Count("tags"))
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Literal["n"], Never, Never, <Protocol with members 'n'>]
reveal_type(counted.extra(where=["pages > 1"]))
counted.extra(where=["pages > 1"]).order_by("n")  # ok

# error: [invalid-field-lookup] "Model `Post` has no field `titel`"
Post.objects.extra(where=["pages > 1"]).order_by("titel")
```

Each key of its `select` is a name of the query's `extra_select`, which `order_by()`, `values()`,
`values_list()`, `earliest()` and `latest()` take whole, and every other method refuses with a
`FieldError`, as `filter()` does. A row has an attribute for each, which the SQL leaves `Unknown`:

`extra_select.py`:

```py
from main import Post

selected = Post.objects.extra(select={"long": "pages > 100"})
# revealed: QuerySet[Post, Post] & DjangoQueryNames[Never, Never, Literal["long"], <Protocol with members 'long'>]
reveal_type(selected)
selected.order_by("-long")  # ok
selected.values("long")  # ok
selected.latest("long")  # ok
Post.objects.extra({"long": "pages > 100"}).order_by("long")  # ok
reveal_type(selected.get().long)  # revealed: Unknown

# error: [invalid-field-lookup] "Model `Post` has no field `long`"
selected.filter(long=True)
# error: [invalid-field-lookup] "Model `Post` has no field `long`"
selected.order_by("long__isnull")
# error: [invalid-field-lookup] "Model `Post` has no field `long`"
Post.objects.extra(select=None, where=["pages > 1"]).order_by("long")
# error: [missing-attribute] "Object of type `Post` has no attribute `long`"
Post.objects.get().long
```

A `select` that isn't a dict display has names that aren't known, which only the methods that take
one read:

`extra_select_unknown.py`:

```py
from main import Post

def select_from(select: dict[str, str]) -> None:
    Post.objects.extra(select=select).order_by("long")  # ok
    # error: [invalid-field-lookup] "Model `Post` has no field `long`"
    Post.objects.extra(select=select).filter(long=True)
```

## Annotation names a model's fields have

`annotate()` and `alias()` refuse to add an expression under the name of one of the fields
`Options.get_fields()` lists for the model, or the attname of one: its own fields, its parents', the
automatic `id`, and the relations other models declare to it under their query names. `pk` is none
of them, nor is a property, a reverse accessor, or a relation whose related name hides it. A name an
earlier call added may be given again.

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
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Post(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="posts")
    editor = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="+", related_query_name="edited")

    @property
    def headline(self) -> str:
        return self.title
```

`annotate.py`:

```py
from django.db.models import Count, F, Value
from main import Author, Post

# error: [invalid-field-lookup] "The annotation `title` conflicts with a field of model `Post`"
Post.objects.annotate(title=F("author__name"))
# error: [invalid-field-lookup] "The annotation `author_id` conflicts with a field of model `Post`"
Post.objects.alias(author_id=Value(1))
# error: [invalid-field-lookup] "The annotation `id` conflicts with a field of model `Post`"
Post.objects.filter(title="x").annotate(id=Value(1))
# error: [invalid-field-lookup] "The annotation `posts` conflicts with a field of model `Author`"
Author.objects.annotate(posts=Count("posts"))

Post.objects.annotate(pk=Value(1))  # ok
Post.objects.annotate(headline=Value("x"))  # ok
Author.objects.annotate(edited=Count("edited"))  # ok
Post.objects.annotate(n=Count("id")).annotate(n=Count("id"))  # ok
```

After `values()` or `values_list()` django refuses the names of the columns selected instead, and a
queryset of such rows is not checked:

`values.py`:

```py
from django.db.models import Value
from main import Post

Post.objects.values().annotate(title=Value("x"))  # ok
```

## The field names of a `ModelAdmin`'s options

django's admin checks resolve the names in a registered `ModelAdmin`'s options against the model it
is registered for, and report one naming nothing as `admin.E108`, `admin.E116`, `admin.E033` and the
like. the changelist's search raises a `FieldError` for a `search_fields` path naming no field.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    slug = models.SlugField()
    published = models.DateField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Book

@admin.register(Book)
class BookAdmin(admin.ModelAdmin[Book]):
    list_display = ["title", "author__name", "loud_title", "__str__"]  # ok
    list_filter = ["author__name", "published"]  # ok
    search_fields = ["^title", "=author__name"]  # ok
    prepopulated_fields = {"slug": ("title",)}  # ok
    date_hierarchy = "published"  # ok

    def loud_title(self, book: Book) -> str:
        return book.title.upper()

class TypoAdmin(admin.ModelAdmin[Book]):
    # error: [invalid-field-lookup] "`titel` is not a field of model `Book`, nor an attribute of it or of admin `TypoAdmin` (in `list_display`)"
    list_display = ["titel"]
    # error: [invalid-field-lookup] "Model `Author` has no field `nme` (in `list_filter`)"
    list_filter = ["author__nme"]
    # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `search_fields`)"
    search_fields = ["titel"]
    # error: [invalid-field-lookup] "Model `Book` has no field `athor` (in `raw_id_fields`)"
    raw_id_fields = ["athor"]
    # error: [invalid-field-lookup] "Model `Book` has no field `athor` (in `list_select_related`)"
    list_select_related = ["athor"]

admin.site.register(Book, TypoAdmin)
```

## `list_display_links` and `fields` of a `ModelAdmin`

django's admin checks refuse an entry of `list_display_links` that isn't an entry of `list_display`
(`admin.E111`), whose default is `("__str__",)`, unless the admin gives its own
`get_list_display()`. no check reads the names in `fields`: the change form's `get_form()` hands
them to `modelform_factory`, less those `readonly_fields` and `exclude` give, and raises a
`FieldError` for a name that is neither a field of the model nor one the admin's form declares.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class Box(models.Model):
    name = models.CharField(max_length=10)

class Crate(models.Model):
    name = models.CharField(max_length=10)
    code = models.CharField(max_length=10, editable=False)

class Bin(models.Model):
    name = models.CharField(max_length=10)
```

`main/admin.py`:

```py
from django import forms
from django.contrib import admin
from django.http import HttpRequest

from main.models import Bin, Box, Crate, Shelf

class ShelfForm(forms.ModelForm[Shelf]):
    extra = forms.CharField()

@admin.register(Shelf)
class ShelfAdmin(admin.ModelAdmin[Shelf]):
    form = ShelfForm
    list_display = ["name", "label"]
    list_display_links = ["name", "label"]  # ok
    fields = ["name", ("label", "extra")]  # ok
    readonly_fields = ["label"]

    @admin.display(description="label")
    def label(self, obj: Shelf) -> str:
        return obj.name

@admin.register(Box)
class BoxAdmin(admin.ModelAdmin[Box]):
    # error: [invalid-field-lookup] "`name` is not an entry of `list_display` of admin `BoxAdmin` (in `list_display_links`)"
    list_display_links = ["__str__", "name"]
    # error: [invalid-field-lookup] "Model `Box` has no field `nme` (in `fields`)"
    fields = ["name", "nme"]

@admin.register(Crate)
class TypoAdmin(admin.ModelAdmin[Crate]):
    list_display = ("name",)
    # error: [invalid-field-lookup] "`nme` is not an entry of `list_display` of admin `TypoAdmin` (in `list_display_links`)"
    list_display_links = ("nme",)
    # error: [invalid-field-lookup] "Model `Crate` has no field `extra` (in `fields`)"
    # error: [invalid-field-lookup] "`code` of model `Crate` is not an editable field, which a model form can't name (in `fields`)"
    fields = ["name", "extra", "code"]

@admin.register(Bin)
class ShownAdmin(admin.ModelAdmin[Bin]):
    list_display = ["name"]
    list_display_links = ["id"]  # ok
    fields = ["name", "nme"]  # ok
    exclude = ["nme"]

    def get_list_display(self, request: HttpRequest) -> tuple[str, ...]:
        return ("name", "id")
```

## A many-to-many field with a through model in a `ModelAdmin`'s `fields`

django's admin checks refuse a many-to-many field given a through model of its own in `fields`, on
its own or in a tuple of names shown on one line (`admin.E013`): django makes a through model only
for a field given none. They check `fields` only where `fieldsets` is unset or empty and no name is
given twice, which they refuse otherwise, and leave out an entry of `readonly_fields`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Tag(models.Model):
    name = models.CharField(max_length=10)

class Item(models.Model):
    price = models.IntegerField()
    tags = models.ManyToManyField(Tag, through="Tagging", related_name="+")
    labels = models.ManyToManyField(Tag, through="main.Labelling", related_name="+")
    plain = models.ManyToManyField(Tag, related_name="+")

class Tagging(models.Model):
    item = models.ForeignKey(Item, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)

class Labelling(models.Model):
    item = models.ForeignKey(Item, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)

class Tagged(models.Model):
    tags = models.ManyToManyField(Tag, through="Link", related_name="+")

    class Meta:
        abstract = True

class Post(Tagged):
    title = models.CharField(max_length=10)

class Link(models.Model):
    post = models.ForeignKey(Post, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)

class Note(models.Model):
    text = models.CharField(max_length=10)
    tags = models.ManyToManyField(Tag, through="Noting", related_name="+")

class Noting(models.Model):
    note = models.ForeignKey(Note, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Item, Note, Post

@admin.register(Item)
class ItemAdmin(admin.ModelAdmin[Item]):
    # snapshot: invalid-field-lookup
    # error: [invalid-field-lookup] "`fields` can't name the many-to-many field `labels` of model `Item`, which has a through model of its own"
    fields = ["price", "tags", ("plain", "labels")]

@admin.register(Post)
class PostAdmin(admin.ModelAdmin[Post]):
    # error: [invalid-field-lookup] "`fields` can't name the many-to-many field `tags` of model `Post`, which has a through model of its own"
    fields = ["title", "tags"]

@admin.register(Note)
class NoteAdmin(admin.ModelAdmin[Note]):
    fields = ["text", "tags"]  # ok
    readonly_fields = ["tags"]
```

```snapshot
error[invalid-field-lookup]: `fields` can't name the many-to-many field `tags` of model `Item`, which has a through model of its own
 --> src/main/admin.py:9:24
  |
9 |     fields = ["price", "tags", ("plain", "labels")]
  |                        ^^^^^^
```

## A many-to-many field with a through model in a `ModelAdmin`'s `fieldsets`

django's admin checks read the `fields` of each of an admin's `fieldsets` as they read `fields`, and
refuse a many-to-many field given a through model of its own there too (`admin.E013`). They read
them whether `fields` is set or not, and pass over a pair they refuse on its own, as one giving a
name a pair before it gives (`admin.E012`).

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Tag(models.Model):
    name = models.CharField(max_length=10)

class Item(models.Model):
    price = models.IntegerField()
    tags = models.ManyToManyField(Tag, through="Tagging", related_name="+")
    plain = models.ManyToManyField(Tag, related_name="+")

class Tagging(models.Model):
    item = models.ForeignKey(Item, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)

class Note(models.Model):
    text = models.CharField(max_length=10)
    tags = models.ManyToManyField(Tag, through="Noting", related_name="+")

class Noting(models.Model):
    note = models.ForeignKey(Note, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)

class Entry(models.Model):
    text = models.CharField(max_length=10)
    tags = models.ManyToManyField(Tag, through="Filing", related_name="+")

class Filing(models.Model):
    entry = models.ForeignKey(Entry, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Entry, Item, Note

@admin.register(Item)
class ItemAdmin(admin.ModelAdmin[Item]):
    fieldsets = [
        (None, {"fields": ["price"]}),
        # snapshot: invalid-field-lookup
        ("Tags", {"fields": [("plain", "tags")]}),
    ]

@admin.register(Note)
class NoteAdmin(admin.ModelAdmin[Note]):
    fieldsets = [(None, {"fields": ["text", "tags"]})]  # ok
    readonly_fields = ["tags"]

@admin.register(Entry)
class EntryAdmin(admin.ModelAdmin[Entry]):
    fieldsets = [(None, {"fields": ["text"]}), (None, {"fields": ["text", "tags"]})]  # ok
```

```snapshot
error[invalid-field-lookup]: `fieldsets` can't name the many-to-many field `tags` of model `Item`, which has a through model of its own
  --> src/main/admin.py:10:40
   |
10 |         ("Tags", {"fields": [("plain", "tags")]}),
   |                                        ^^^^^^
```

## The names in a `ModelAdmin`'s `fieldsets`

The change form's `get_form()` flattens the `fields` of every pair of `fieldsets`, where it is set,
and hands the names to `modelform_factory` as it does `fields`, less those `readonly_fields` and
`exclude` give. The form raises a `FieldError` for a name that is neither a field of the model nor
one the admin's form declares, and for a field that isn't editable. A pair `get_form()` can't
flatten raises before the form is made, so a `fieldsets` holding one is left alone.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class Box(models.Model):
    name = models.CharField(max_length=10)
    code = models.CharField(max_length=10, editable=False)

class Bin(models.Model):
    name = models.CharField(max_length=10)
```

`main/admin.py`:

```py
from django import forms
from django.contrib import admin

from main.models import Bin, Box, Shelf

class ShelfForm(forms.ModelForm[Shelf]):
    extra = forms.CharField()

@admin.register(Shelf)
class ShelfAdmin(admin.ModelAdmin[Shelf]):
    form = ShelfForm
    fieldsets = [(None, {"fields": ["name", ("label", "extra")]})]  # ok
    readonly_fields = ["label"]

    @admin.display(description="label")
    def label(self, obj: Shelf) -> str:
        return obj.name

@admin.register(Box)
class BoxAdmin(admin.ModelAdmin[Box]):
    fieldsets = [
        (None, {"fields": ["name"]}),
        # error: [invalid-field-lookup] "Model `Box` has no field `nme` (in `fieldsets`)"
        # error: [invalid-field-lookup] "`code` of model `Box` is not an editable field, which a model form can't name (in `fieldsets`)"
        ("More", {"fields": [("nme", "code")], "classes": ["collapse"]}),
    ]

@admin.register(Bin)
class BinAdmin(admin.ModelAdmin[Bin]):
    fieldsets = [  # error: [invalid-assignment]
        (None, {"fields": ["name", "nme"]}),  # ok
        # error: [missing-typed-dict-key]
        ("More", {"classes": ["collapse"]}),
    ]
```

## `fields` beside an empty `fieldsets`

`get_fieldsets()` gives `fieldsets` only where it is truthy, and otherwise one pair holding
`fields`, so the change form reads `fields` beside an empty `fieldsets` as it reads it where
`fieldsets` is unset. The admin checks read it so too: they check `fields` (`admin.E013` among them)
wherever `fieldsets` is falsy.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Tag(models.Model):
    name = models.CharField(max_length=10)

class Shelf(models.Model):
    name = models.CharField(max_length=10)
    tags = models.ManyToManyField(Tag, through="Tagging", related_name="+")

class Tagging(models.Model):
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)
    tag = models.ForeignKey(Tag, on_delete=models.CASCADE)

class Box(models.Model):
    name = models.CharField(max_length=10)

class Bin(models.Model):
    name = models.CharField(max_length=10)

class Crate(models.Model):
    name = models.CharField(max_length=10)
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Bin, Box, Crate, Shelf

@admin.register(Shelf)
class ShelfAdmin(admin.ModelAdmin[Shelf]):
    # error: [invalid-field-lookup] "Model `Shelf` has no field `nme` (in `fields`)"
    # error: [invalid-field-lookup] "`fields` can't name the many-to-many field `tags` of model `Shelf`, which has a through model of its own"
    fields = ["name", "nme", "tags"]
    fieldsets = []

@admin.register(Box)
class BoxAdmin(admin.ModelAdmin[Box]):
    # error: [invalid-field-lookup] "Model `Box` has no field `nme` (in `fields`)"
    fields = ["name", "nme"]
    fieldsets = ()

class NoFieldsetsAdmin(admin.ModelAdmin[Bin]):
    fieldsets = []

@admin.register(Bin)
class BinAdmin(NoFieldsetsAdmin):
    # error: [invalid-field-lookup] "Model `Bin` has no field `nme` (in `fields`)"
    fields = ["name", "nme"]

@admin.register(Crate)
class CrateAdmin(admin.ModelAdmin[Crate]):
    fields = ["name", "nme"]  # ok
    fieldsets = [(None, {"fields": ["name"]})]
```

## A list of names in a `ModelAdmin`'s `fields` or `fieldsets`

The change form's `get_form()` flattens a list of names in `fields`, or in the `fields` of a pair of
`fieldsets`, as it flattens a tuple of names. The admin checks take only a tuple as a group of
names: they look a list up with `Options.get_field` as one name, which raises `TypeError`, so
`manage.py check`, `runserver` and the test runner all fail. They don't reach a list in a pair they
refuse on its own (`admin.E012` here), nor in `fields` beside a `fieldsets` (`admin.E005`).

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "main",
]
```

`main/__init__.py`:

```py
```

`main/models.py`:

```py
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=10)
    code = models.CharField(max_length=10)

class Box(models.Model):
    name = models.CharField(max_length=10)
    code = models.CharField(max_length=10)

class Bin(models.Model):
    name = models.CharField(max_length=10)

class Crate(models.Model):
    name = models.CharField(max_length=10)

class Tray(models.Model):
    name = models.CharField(max_length=10)
```

`main/admin.py`:

```py
from django.contrib import admin

from main.models import Bin, Box, Crate, Shelf, Tray

@admin.register(Shelf)
class ShelfAdmin(admin.ModelAdmin[Shelf]):
    fieldsets = [(None, {"fields": [("name", "code")]})]  # ok

@admin.register(Box)
class BoxAdmin(admin.ModelAdmin[Box]):
    fieldsets = [(None, {"fields": [["name", "code"]]})]  # snapshot: invalid-field-lookup

@admin.register(Bin)
class BinAdmin(admin.ModelAdmin[Bin]):
    # error: [invalid-field-lookup] "A list of field names in `fields` crashes django's admin checks"
    # error: [invalid-field-lookup] "Model `Bin` has no field `nme` (in `fields`)"
    fields = (["name", "nme"],)

@admin.register(Crate)
class CrateAdmin(admin.ModelAdmin[Crate]):
    fieldsets = [(None, {"fields": ["name", ["name"]]})]  # ok

@admin.register(Tray)
class TrayAdmin(admin.ModelAdmin[Tray]):
    fields = (["name"],)  # ok
    fieldsets = [(None, {"fields": ["name"]})]
```

```snapshot
error[invalid-field-lookup]: A list of field names in `fieldsets` crashes django's admin checks
  --> src/main/admin.py:11:37
   |
11 |     fieldsets = [(None, {"fields": [["name", "code"]]})]  # snapshot: invalid-field-lookup
   |                                     ^^^^^^^^^^^^^^^^
info: they read a tuple as a group of names, and look a list up as one name, raising `TypeError: unhashable type: 'list'`
help: write the group as a tuple
```

## The `*_or_create` family's own keywords

`defaults` and `create_defaults` carry the values to apply on create; they are django's own
keywords, not lookups, so they name no field and are not resolved as one.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet", "defaults"]
```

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

A row these methods create is made of the lookup keys and the values, whose keys django reads with
`Options.get_field`, or as a property with a setter. It raises a `FieldError` for any other, a `__`
path among them:

`defaults.py`:

```py
from django.db import models

from mdtest_snippet import Author

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    @property
    def heading(self) -> str:
        return self.title

    @heading.setter
    def heading(self, value: str) -> None:
        self.title = value

Book.objects.get_or_create(title="x", defaults={"author_id": 1, "pk": 7, "heading": "y"})  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `defaults`)"
Book.objects.get_or_create(author_id=1, defaults={"titel": "x"})

# error: [invalid-field-lookup] "Model `Book` has no field `author__name` (in `defaults`)"
Book.objects.get_or_create(title="x", defaults={"author__name": "y"})

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `create_defaults`)"
Book.objects.update_or_create(author_id=1, create_defaults={"titel": "x"})
```

## Reverse relations in lookups

A lookup can span a relation from its other end: django finds the relations other models declare to
a model under each relation's *query name*, which is not the name of its reverse accessor. ty
resolves the relations declared in the model's own module, as it does for reverse accessors.

### The default query name

Without a `related_name`, the query name is the declaring model's name in lower case: `book`, where
the accessor is `book_set`. The lookup continues on the declaring model, so a typo after the
relation is reported against that model.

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

# A `ForeignObject` takes its related name after the fields it joins on.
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
from typing import Any
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Shelf(models.Model):
    name = models.CharField(max_length=100)

OPTIONS: dict[str, Any] = {"related_name": "items"}

class Item(models.Model):
    # the options may hold a literal `null=` as well as one these stubs deprecate, so the
    # overloads they leave possible are not all deprecated
    shelf = models.ForeignKey(Shelf, models.CASCADE, **OPTIONS)  # no diagnostic

Shelf.objects.filter(items__id=1)  # no diagnostic
Shelf.objects.filter(entries__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `item` (in lookup `item__id`)"
Author.objects.filter(item__id=1)
```

### A field class that inherits django's constructor

A subclass of a relation field that defines no constructor of its own binds its arguments as
django's does.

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

A field class that defines its own constructor is read through it, as it hands its arguments on to
django's: here `"writings"` reaches django's `related_name`, so `book` is not a name of the
relation's.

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

# error: [invalid-field-lookup] "Model `Author` has no field `book` (in lookup `book__title`)"
Author.objects.filter(book__title="x")

# A constructor that hands on whatever it is given, a default for `on_delete` aside, is read the same
# way, the model it points at included.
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

# error: [invalid-field-lookup] "Model `Author` has no field `magazine` (in lookup `magazine__id`)"
Author.objects.filter(magazine__id=1)
```

### Many-to-many and one-to-one relations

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

### Relations to the model itself

A relation to `"self"` is declared to the model itself, so a lookup on that model spans it. A
symmetrical many-to-many relation has no query name a lookup can use.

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
from django.db import models

class Person(models.Model):
    name = models.CharField(max_length=100)
    friends = models.ManyToManyField("self")
    followers = models.ManyToManyField("self", symmetrical=False, related_name="following")
    mentor = models.ForeignKey("self", null=True, on_delete=models.CASCADE, related_query_name="mentee")

Person.objects.filter(following__name="x")  # no diagnostic
Person.objects.filter(mentee__name="x")  # no diagnostic
Person.objects.filter(friends__name="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Person` has no field `nmae` (in lookup `following__nmae`)"
Person.objects.filter(following__nmae="x")

# error: [invalid-field-lookup] "Model `Person` has no field `person` (in lookup `person__name`)"
Person.objects.filter(person__name="x")

# A relation to `"self"` an abstract model declares relates each concrete model inheriting it to
# itself.
from django.db import models

class Tree(models.Model):
    name = models.CharField(max_length=100)
    parent = models.ForeignKey("self", null=True, on_delete=models.CASCADE, related_name="%(class)s_children")

    class Meta:
        abstract = True

class Section(Tree):
    pass

class Tag(Tree):
    pass

Section.objects.filter(section_children__name="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Section` has no field `tag_children` (in lookup `tag_children__name`)"
Section.objects.filter(tag_children__name="x")
```

### `Meta.default_related_name` and `%(class)s`

A model's `Meta.default_related_name` is the related name of each of its relations that gives none.
django formats a related name with the declaring model's names, so `%(class)s` reads as the model's
name in lower case. A relation an abstract model declares belongs to each concrete model inheriting
it.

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

A query name with `%(app_label)s` is formatted with the declaring model's app label, as an accessor
name is.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["blog"]
```

`blog/__init__.py`:

```py
```

`blog/models.py`:

```py
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Comment(models.Model):
    text = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(app_label)s_%(class)s_set")

class Pin(models.Model):
    text = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="%(app_label)s_pins")

    class Meta:
        app_label = "news"

Author.objects.filter(blog_comment_set__text="x")  # no diagnostic
Author.objects.filter(news_pins__text="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Comment` has no field `txet` (in lookup `blog_comment_set__txet`)"
Author.objects.filter(blog_comment_set__txet="x")

# error: [invalid-field-lookup] "Model `Author` has no field `comment_set` (in lookup `comment_set__text`)"
Author.objects.filter(comment_set__text="x")

# error: [invalid-field-lookup] "Model `Author` has no field `blog_pins` (in lookup `blog_pins__text`)"
Author.objects.filter(blog_pins__text="x")
```

### Multi-table inheritance

A model inheriting from a concrete model is linked to it by a one-to-one field django adds, whose
query name is the child's name. A child's lookups also span the relations declared to its parent,
except the parent's links to its children.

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

# The link is a field of the child's, named after the parent, with the `_id` attribute every
# one-to-one field has.
restaurant = Restaurant.objects.get(pk=1)
reveal_type(restaurant.place_ptr)  # revealed: Place
reveal_type(restaurant.place_ptr_id)  # revealed: int
Restaurant.objects.filter(place_ptr__name="x")  # no diagnostic
Restaurant.objects.values("place_ptr")  # no diagnostic
Restaurant(place_ptr_id=1, seats=4)  # no diagnostic

# error: [invalid-field-lookup] "Model `Place` has no field `nme` (in lookup `place_ptr__nme`)"
Restaurant.objects.filter(place_ptr__nme="x")

# django leaves a parent's links out of the relations its children inherit from it, so a child spans
# neither its own link nor its siblings' — whether django adds the link or the child declares it with
# `parent_link=True` — and a grandchild spans neither its parent's link nor its grandparent's.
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

# A grandchild has its own link to its parent, and the link its parent has to the grandparent. A child
# that declares its link has no other.
reveal_type(Pizzeria.objects.get(pk=1).restaurant_ptr)  # revealed: Restaurant
reveal_type(Pizzeria.objects.get(pk=1).place_ptr_id)  # revealed: int
Pizzeria.objects.filter(place_ptr__name="x")  # no diagnostic
Cafe.objects.filter(place__name="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Cafe` has no field `place_ptr` (in lookup `place_ptr__id`)"
Cafe.objects.filter(place_ptr__id=1)

# A link whose `parent_link` can't be read may be either, so a child reports neither its name nor that
# of the link django would add in its place.
def is_link() -> bool:
    return True

class Diner(Place):
    place = models.OneToOneField(Place, on_delete=models.CASCADE, parent_link=is_link(), related_name="diner_link")

Restaurant.objects.filter(diner_link__id=1)  # no diagnostic
Diner.objects.filter(place_ptr__id=1)  # no diagnostic

# A link whose `to` is a string may point at any model, so here too a child reports neither its name
# nor that of the link django would add in its place.
class Bistro(Place):
    place = models.OneToOneField("Place", on_delete=models.CASCADE, parent_link=True, related_name="bistro_link")

Bistro.objects.filter(place_ptr__id=1)  # no diagnostic

# django adds the link only where the child has no attribute of its name, whether the child's own body
# binds it or a class it inherits from does. A child that has one has no link, nor the link's `_id`
# attribute, and the parent has no relation back to it.
class Tavern(Place):
    def place_ptr(self) -> int:
        return 1

class Linkless:
    place_ptr = None

class Inn(Place, Linkless):
    pass

# error: [missing-attribute] "Object of type `Tavern` has no attribute `place_ptr_id`"
Tavern().place_ptr_id

# error: [unknown-argument] "Argument `place_ptr_id` does not match any known parameter"
Inn(place_ptr_id=1)

# error: [invalid-field-lookup] "Model `Inn` has no field `place_ptr`"
Inn.objects.filter(place_ptr=1)

# error: [invalid-field-lookup] "Model `Place` has no field `tavern` (in lookup `tavern__id`)"
Place.objects.filter(tavern__id=1)

# A proxy model shares its parent's table, so django adds no link for it, and its lookups are those of
# the concrete model it stands for, that model's links to its children included.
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

reveal_type(Author.objects.get(pk=1).shop_owned)  # revealed: RelatedManager[Shop, QuerySet[Shop, Shop]]
Author.objects.filter(shop_owned__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Author` has no field `place_owned` (in lookup `place_owned__id`)"
Author.objects.filter(place_owned__id=1)

# django does not copy a field that a class before the abstract model in the child's mro already has:
# a concrete parent among its own fields, any other class among its attributes. A child that inherits
# the abstract model through a concrete parent first has the parent's field rather than a copy, so the
# relation is the parent's alone.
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

# A non-field attribute of a concrete parent does not count: django only looks at a concrete parent's
# fields.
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

# error: [missing-attribute] "Object of type `Hotel` has no attribute `branded_ptr_id`"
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

reveal_type(Place.objects.get(pk=1).voucher_set)  # revealed: RelatedManager[Voucher, QuerySet[Voucher, Voucher]]
reveal_type(FancyPlace.objects.get(pk=1).voucher_set)  # revealed: RelatedManager[Voucher, QuerySet[Voucher, Voucher]]

# error: [invalid-field-lookup] "Model `Voucher` has no field `cod` (in lookup `voucher__cod`)"
Place.objects.filter(voucher__cod="x")
```

### Generic relations

A `GenericRelation` is spanned from the model it points at only under its `related_query_name`:
without one, django hides the relation.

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

class Entry(models.Model):
    author_ref = models.IntegerField()
    author = models.ForeignObject(Author, on_delete=models.CASCADE, from_fields=["author_ref"], to_fields=["id"])

Author.objects.filter(entry__author_ref=1)  # no diagnostic
reveal_type(Author.objects.get(pk=1).entry_set)  # revealed: RelatedManager[Entry, QuerySet[Entry, Entry]]

# error: [invalid-field-lookup] "Model `Entry` has no field `author_rf` (in lookup `entry__author_rf`)"
Author.objects.filter(entry__author_rf=1)
```

### A `Meta` that inherits `abstract`

django reads `abstract` off a model's `Meta` as an attribute, through that `Meta`'s own bases. Once
it has made an abstract model, it sets `abstract = False` on the `Meta` it took from that model, so
the documented idiom of a child's `Meta` inheriting its abstract parent's makes a concrete model,
and the relations it declares are its own.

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

# A `Meta` that is not one a model's body defines may have been bound as the `Meta` of an abstract
# model elsewhere, and reset there, so an `abstract = True` read from it may no longer hold. A model
# whose `Meta` inherits one, or is one, may be concrete, and the relations it declares are not
# reported.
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

# A model whose abstractness can't be told may declare its relations or not, so their names are not
# reported on the models they point at. On any other model they are.
def is_abstract() -> bool:
    return True

class Undecided(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta:
        abstract = is_abstract()

Author.objects.filter(undecided__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Child` has no field `undecided` (in lookup `undecided__id`)"
Child.objects.filter(undecided__id=1)

# A model with no `Meta` of its own takes its options from the `Meta` it inherits, `abstract` among
# them. `ModelBase` registers such a model, popping no `Meta` from it, but where the inherited `Meta`
# says abstract, the model is abstract to the models inheriting from it, and declares no relations.
# Here that `Meta` is one a class that is not a model keeps, so whether it says abstract can't be
# told.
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

# A base of a `Meta` that defines `__init_subclass__` runs code of its own as the `Meta` is made,
# which may set `abstract` on it, so what that `Meta` says can't be told.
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
    reveal_type(team.thing_set)  # revealed: RelatedManager[Thing, QuerySet[Thing, Thing]]

Team.objects.filter(thing__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Team` has no field `thng` (in lookup `thng__id`)"
Team.objects.filter(thng__id=1)

# django links an abstract model to its concrete parents as it does a concrete one, so a model whose
# abstractness can't be told has its links all the same. A model inheriting it may be linked to it,
# where it is concrete, so the name of that link is not reported, but django names a link after a
# model's concrete model, so no link is ever named after a proxy model it inherits from.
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

# error: [missing-attribute] "Object of type `Campus` has no attribute `siteproxy_ptr_id`"
Campus().siteproxy_ptr_id
```

### A model whose abstractness depends on itself

django evaluates a model's `Meta` while its class statement runs, before it registers the model's
relations, so the value can't see the accessor the model's own relation adds: at runtime, reading it
raises. Whether such a model is abstract can't be told, so it may keep its `Meta`, and its relation
may be registered: the relation's query name is not reported, though a name no relation has still
is.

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

    Guest.Meta  # no diagnostic
```

### A self-dependent abstractness read at module level

Read first at module level rather than in a function, the answer is the same. An accessor django may
add reads as what it would be.

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=100)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.member_set is not None

Club.objects.filter(member__id=1)  # no diagnostic
reveal_type(Club().member_set)  # revealed: RelatedManager[Member, QuerySet[Member, Member]]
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

`Member`'s `Meta` reads an accessor of a model created after it, which it can't see, so whether
`Member` is abstract can't be told. `Guest`'s reads `Member`'s accessor, which django may have added
by then: where it has, `Guest` is abstract, and where it hasn't, reading it raises, so `Guest` is
abstract wherever it is made at all, and `Club` gets no accessor from it.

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

class Club(models.Model):
    name = models.CharField(max_length=100)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        # error: [missing-attribute] "Class `Club` has no attribute `guest_set`"
        abstract = Club.guest_set is not None

class Guest(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        abstract = Club.member_set is not None

Club.objects.filter(member__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Club` has no field `guest` (in lookup `guest__id`)"
Club.objects.filter(guest__id=1)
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

### What a value read while a class statement runs sees

A value django reads while a class statement runs, an option of its `Meta` or an argument of one of
its fields, sees what the classes created before it added: the accessor of a relation declared
earlier in the module is there, and that of one declared later is not.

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

class Club(models.Model):
    name = models.CharField(max_length=100)

class Before(models.Model):
    class Meta:
        abstract = Club.late is None

class Late(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="late")

class After(models.Model):
    class Meta:
        abstract = Club.late is None

def _():
    Before.Meta  # no diagnostic

    # error: [missing-attribute] "Class `After` has no attribute `Meta`"
    After.Meta
```

### Related names that read the accessors of earlier relations

Each related name here reads the accessor the relation before it adds, so each relation is named
after the one before it, as django names it.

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

class Club(models.Model):
    name = models.CharField(max_length=100)

class First(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r1")

class Second(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r2" if Club.r1 is not None else "no2")

class Third(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r3" if Club.r2 is not None else "no3")

class Fourth(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r4" if Club.r3 is not None else "no4")

class Fifth(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r5" if Club.r4 is not None else "no5")

class Sixth(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r6" if Club.r5 is not None else "no6")

def _():
    Club.objects.filter(r1__id=1, r2__id=1, r3__id=1, r4__id=1, r5__id=1, r6__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `no2` (in lookup `no2__id`)"
    Club.objects.filter(no2__id=1)

    # error: [invalid-field-lookup] "Model `Club` has no field `no6` (in lookup `no6__id`)"
    Club.objects.filter(no6__id=1)
```

### A proxy model whose `Meta` reads its own parent link

```py
from django.db import models

class Place(models.Model):
    name = models.CharField(max_length=100)

class Restaurant(Place):
    class Meta:
        proxy = Place.restaurant is not None

Restaurant.objects.all()  # no diagnostic
Place.objects.filter(restaurant__id=1)  # no diagnostic
```

### A value that calls a function returning a later model

A function may run at any time, so in its body what django adds to a model is not known: here, while
`Restaurant`'s `Meta` is read, the `Pizzeria` the function makes has no parameters django gives it.

```py
from django.db import models

class Place(models.Model):
    name = models.CharField(max_length=100)

def make():
    return Pizzeria()

class Restaurant(Place):
    class Meta:
        abstract = make() is None

class Pizzeria(Restaurant):
    pass

Pizzeria(restaurant_ptr=None)  # no diagnostic
Place.objects.filter(restaurant__id=1)  # no diagnostic
```

### Values that read a model of another module

A model of a module the current one imports, which imports nothing that imports the current one, is
created before any of the current module's statements runs, so a value read there sees all that
django added to it.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["app"]
```

`app/__init__.py`:

```py
```

`app/base.py`:

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=100)

class Membership(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="members")

class Timestamped(models.Model):
    class Meta:
        abstract = True
        ordering = ["id"]
```

`app/models.py`:

```py
from django.db import models
from app.base import Club, Timestamped

class Author(models.Model):
    name = models.CharField(max_length=100)

class Post(Timestamped):
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="posts" if Club.members is not None else "no")

    class Meta(Timestamped.Meta):
        pass

def _():
    Author.objects.filter(posts__id=1)  # no diagnostic
    Post.Meta  # no diagnostic

    # error: [invalid-field-lookup] "Model `Author` has no field `no` (in lookup `no__id`)"
    Author.objects.filter(no__id=1)
```

### Values that read a model of a module in an import cycle

Either module of an import cycle may be the first one executed, so neither is known to be created
before the other: a value that reads what django added to a model of the other one can't be told.

`shop/__init__.py`:

```py
```

`shop/catalog.py`:

```py
from django.db import models
import shop.orders

class Product(models.Model):
    name = models.CharField(max_length=100)

class Variant(models.Model):
    product = models.ForeignKey(Product, on_delete=models.CASCADE, related_name="variants")
```

`shop/orders.py`:

```py
from django.db import models
from shop.catalog import Product

class Customer(models.Model):
    name = models.CharField(max_length=100)

class Order(models.Model):
    customer = models.ForeignKey(
        Customer,
        on_delete=models.CASCADE,
        related_name="orders" if Product.variants is not None else "no",
    )

def _():
    Customer.objects.filter(orders__id=1)  # no diagnostic
    Customer.objects.filter(no__id=1)  # no diagnostic
```

### An import cycle through the `else` of a `let`

The `else` of a `let` runs when its pattern doesn't match, so an import in it is one importing the
module may run, as one in any other branch is: the two modules here are an import cycle.

`market/__init__.py`:

```py
```

`market/catalog.by`:

```by
from django.db import models

let int(_count) := 1 else:
    import market.orders
    raise TypeError

class Product(models.Model):
    name = models.CharField(max_length=100)

class Variant(models.Model):
    product = models.ForeignKey(Product, on_delete=models.CASCADE, related_name="variants")
```

`market/orders.py`:

```py
from django.db import models
from market.catalog import Product

class Customer(models.Model):
    name = models.CharField(max_length=100)

class Order(models.Model):
    customer = models.ForeignKey(
        Customer,
        on_delete=models.CASCADE,
        related_name="orders" if Product.variants is not None else "no",
    )

def _():
    Customer.objects.filter(orders__id=1)  # no diagnostic
    Customer.objects.filter(no__id=1)  # no diagnostic
```

### A model in a package whose `__init__` imports it

A package's `__init__` is already being imported when the modules it imports run, so importing the
package again from one of them runs nothing: the modules of a package are not an import cycle for
that.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["app"]
```

`app/__init__.py`:

```py
```

`app/models/__init__.py`:

```py
from .base import *
from .club import *
```

`app/models/base.py`:

```py
from django.db import models

class Stamped(models.Model):
    status = models.CharField(max_length=1)

    class Meta:
        abstract = True
        ordering = ["status"]
```

`app/models/club.py`:

```py
from django.db import models
from .base import Stamped

class Club(Stamped):
    name = models.CharField(max_length=10)

    class Meta(Stamped.Meta):
        ordering = ["name"]

def _():
    Club.objects.filter(status="a")  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `statuz`"
    Club.objects.filter(statuz="a")
```

### Imports that don't run when their module is imported

An import in a function body runs when the function is called, and one under `if TYPE_CHECKING:`
never runs, so neither makes the module importing them run after the module they name.

`app/__init__.py`:

```py
```

`app/base.py`:

```py
from typing import TYPE_CHECKING

from django.db import models

if TYPE_CHECKING:
    from app.models import Club

class Stamped(models.Model):
    created = models.DateTimeField(auto_now_add=True)

    class Meta:
        abstract = True
        ordering = ["created"]

def latest_club() -> "Club | None":
    from app.models import Club

    return Club.objects.first()
```

`app/models.py`:

```py
from django.db import models
from app.base import Stamped

class Club(Stamped):
    name = models.CharField(max_length=10)

    class Meta(Stamped.Meta):
        ordering = ["name"]

class Member(Stamped):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

def _():
    Club.objects.filter(created__isnull=False, member__id=1)  # no diagnostic
```

### A `Meta` inheriting one whose model's abstractness can't be told

`Stamped` is made by a module in an import cycle with the one making `Club`, so whether `Club`'s
`Meta` inherits an abstract one, and so whether `Club` is abstract and keeps its `Meta`, can't be
told: the `Meta` overrides nothing that can be reported.

`cyc/__init__.py`:

```py
```

`cyc/base.py`:

```py
from django.db import models
import cyc.models

class Stamped(models.Model):
    class Meta:
        abstract = True
        ordering = ["id"]
```

`cyc/models.py`:

```py
from django.db import models
from cyc.base import Stamped

class Club(Stamped):
    name = models.CharField(max_length=10)

    class Meta(Stamped.Meta):
        ordering = ["name"]
```

### Models made by one compound statement

The statements of a block run in order, so a model made earlier in the same `try:` or `if` block is
created before a later one in it.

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
import sys
from django.db import models

try:
    class Club(models.Model):
        name = models.CharField(max_length=10)

    class Member(models.Model):
        club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="members")

except ImportError:
    pass

if sys.version_info >= (3, 8):
    class Shelf(models.Model):
        name = models.CharField(max_length=10)

    class Book(models.Model):
        shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)

def _():
    Club().members  # no diagnostic
    Shelf().book_set  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `membrs` (in lookup `membrs__id`)"
    Club.objects.filter(membrs__id=1)
```

### Models a block certainly made

The `else` of a `try` runs only once its body has run to its end, so the models the body makes are
created there. A branch of an `if` whose tests literals decide is taken whatever the program, as the
body of `if True:` is, so once the `if` has run, so have all of that branch's statements.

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

try:
    class Club(models.Model):
        name = models.CharField(max_length=10)

    class Guest(models.Model):
        club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="guests")

except ImportError:
    raise
else:
    class Member(models.Model):
        club = models.ForeignKey(
            Club,
            on_delete=models.CASCADE,
            related_name="members" if Club.guests is not None else "no",
        )

if True:
    class Shelf(models.Model):
        name = models.CharField(max_length=10)

    class Book(models.Model):
        shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="books")

class Lamp(models.Model):
    shelf = models.ForeignKey(
        Shelf,
        on_delete=models.CASCADE,
        related_name="lamps" if Shelf.books is not None else "no",
    )

def _():
    Club.objects.filter(members__id=1)  # no diagnostic
    Shelf.objects.filter(lamps__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `no` (in lookup `no__id`)"
    Club.objects.filter(no__id=1)

    # error: [invalid-field-lookup] "Model `Shelf` has no field `no` (in lookup `no__id`)"
    Shelf.objects.filter(no__id=1)
```

### Branches a literal test decides

A test whose literals decide it without types takes the same branch whatever the program: `if 0:`
takes its `else`, and `None`, `""` and `b""` are false as `0` is, so a later `elif 1:` is taken. A
test only types decide, as `flag` here, leaves every later branch undecided, and the body of a loop
may stop at any statement, even under `while True:`: which accessors `Shelf` has by `Reader` can't
be told.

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

def get_flag() -> bool:
    return True

flag = get_flag()

class Club(models.Model):
    name = models.CharField(max_length=10)

class Shelf(models.Model):
    name = models.CharField(max_length=10)

if 0:
    pass
else:
    class A(models.Model):
        club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="a_set")

if None:
    pass
elif "":  # error: [redundant-condition]
    pass
elif b"":  # error: [redundant-condition]
    pass
else:
    class B(models.Model):
        club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="b_set")

if 0:
    pass
elif 1:
    class C(models.Model):
        club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="c_set")

if flag:
    pass
elif True:
    class D(models.Model):
        shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="d_set")

while True:
    class E(models.Model):
        shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="e_set")

    break

class Reader(models.Model):
    a = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="ra" if Club.a_set is not None else "na")
    b = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="rb" if Club.b_set is not None else "nb")
    c = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="rc" if Club.c_set is not None else "nc")
    d = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="rd" if Shelf.d_set is not None else "nd")
    e = models.ForeignKey(Shelf, on_delete=models.CASCADE, related_name="re" if Shelf.e_set is not None else "ne")

def _():
    Club.objects.filter(ra__id=1, rb__id=1, rc__id=1)  # no diagnostic
    Shelf.objects.filter(nd__id=1, ne__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `na` (in lookup `na__id`)"
    Club.objects.filter(na__id=1)

    # error: [invalid-field-lookup] "Model `Club` has no field `nb` (in lookup `nb__id`)"
    Club.objects.filter(nb__id=1)

    # error: [invalid-field-lookup] "Model `Club` has no field `nc` (in lookup `nc__id`)"
    Club.objects.filter(nc__id=1)
```

### Many models created before a value

A value sees what each model created before it added however many there are: `Reader` is the
sixteenth model of the module after `Club` and `Later` the seventeenth, and each sees the accessor
of the first model, the eighth and the last one before it.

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

class Club(models.Model):
    name = models.CharField(max_length=10)

class M1(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r1")

class M2(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r2")

class M3(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r3")

class M4(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r4")

class M5(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r5")

class M6(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r6")

class M7(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r7")

class M8(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r8")

class M9(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r9")

class M10(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r10")

class M11(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r11")

class M12(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r12")

class M13(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r13")

class M14(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r14")

class M15(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="r15")

class Reader(models.Model):
    first = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="f" if Club.r1 is not None else "no1")
    eighth = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="g" if Club.r8 is not None else "no8")
    last = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="h" if Club.r15 is not None else "no15")

class Later(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="k" if Club.h is not None else "no16")

def _():
    Club.objects.filter(f__id=1, g__id=1, h__id=1, k__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `no1` (in lookup `no1__id`)"
    Club.objects.filter(no1__id=1)

    # error: [invalid-field-lookup] "Model `Club` has no field `no8` (in lookup `no8__id`)"
    Club.objects.filter(no8__id=1)

    # error: [invalid-field-lookup] "Model `Club` has no field `no15` (in lookup `no15__id`)"
    Club.objects.filter(no15__id=1)

    # error: [invalid-field-lookup] "Model `Club` has no field `no16` (in lookup `no16__id`)"
    Club.objects.filter(no16__id=1)
```

### A relation to a model made in a block that may not have run to its end

A `try:` body may stop at any statement, so `Club` is not known to be created when `Member` is made:
which model `Member`'s relation is registered on can't be told there, and `Club` may still have the
accessor.

```py
from django.db import models

try:
    class Club(models.Model):
        name = models.CharField(max_length=10)

except ImportError:
    raise

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="members")

def _():
    Club().members  # no diagnostic
```

### A mistyped `Meta` option

An option's annotation is checked as any other: the error is reported once.

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=10)

    class Meta:
        # error: [invalid-assignment] "Object of type `None` is not assignable to `bool`"
        abstract: bool = None
        ordering = ["name"]
```

### An option unpacked from a tuple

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

class Club(models.Model):
    name = models.CharField(max_length=10)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="members")

class Kid(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="kids")

    class Meta:
        abstract, verbose_name = Club.members is not None, "kid"

def _():
    # error: [missing-attribute] "Object of type `Club` has no attribute `kids`"
    Club().kids
```

### An option bound in a branch or by a pattern

An option bound in the branches of an `if`, or by the capture of a `match` case, is read as the
class statement runs too: the test and the subject see the accessor `Club`'s earlier relation added,
so both models are abstract, and their relations are not registered on `Club`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet", "shelves"]
```

```py
from django.db import models

class Club(models.Model):
    name = models.CharField(max_length=10)

class Guest(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        if Club.guest_set is not None:
            abstract = True
        else:
            abstract = False

class Visitor(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE)

    class Meta:
        match Club.guest_set is not None:
            case abstract:
                pass

def _():
    Club.objects.filter(guest__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `member` (in lookup `member__id`)"
    Club.objects.filter(member__id=1)

    # error: [invalid-field-lookup] "Model `Club` has no field `visitor` (in lookup `visitor__id`)"
    Club.objects.filter(visitor__id=1)
```

The pattern of a `.by` `let` binds an option the same way, with an `else` or without one.

`shelves.by`:

```by
from django.db import models

class Shelf(models.Model):
    name = models.CharField(max_length=10)

class Book(models.Model):
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)

class Lamp(models.Model):
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)

    class Meta:
        # error: [non-overlapping-type-test]
        let (abstract, _label) := (Shelf.book_set is not None, "lamp")

class Rug(models.Model):
    shelf = models.ForeignKey(Shelf, on_delete=models.CASCADE)

    class Meta:
        # error: [non-overlapping-type-test]
        let bool(abstract) := Shelf.book_set is not None else:
            raise TypeError

def _():
    Shelf.objects.filter(book__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Shelf` has no field `lamp` (in lookup `lamp__id`)"
    Shelf.objects.filter(lamp__id=1)

    # error: [invalid-field-lookup] "Model `Shelf` has no field `rug` (in lookup `rug__id`)"
    Shelf.objects.filter(rug__id=1)
```

### A custom user model

django-stubs declare the `abstract` of `AbstractUser`'s `Meta` with no value, which says nothing of
what it is, so it is read from django's own `AbstractUser`, whose `Meta` says `abstract = True`. A
user model inheriting it is concrete, with a `Meta` of its own or without one: the
`AbstractUser.Meta` it inherits has been reset by django. The relations declared to it, and those it
declares itself, are its own.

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
from django.contrib.auth.models import AbstractUser
from django.db import models

class Member(AbstractUser):
    nickname = models.CharField(max_length=10)

    class Meta(AbstractUser.Meta):  # no diagnostic
        verbose_name = "member"

class Post(models.Model):
    author = models.ForeignKey(Member, on_delete=models.CASCADE)

def _(member: Member):
    reveal_type(member.post_set)  # revealed: RelatedManager[Post, QuerySet[Post, Post]]

Member.objects.filter(post__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Member` has no field `pots` (in lookup `pots__id`)"
Member.objects.filter(pots__id=1)

# One with no `Meta` of its own is concrete too.
class Guest(AbstractUser):
    pass

class Visit(models.Model):
    guest = models.ForeignKey(Guest, on_delete=models.CASCADE)

Guest.objects.filter(visit__id=1)  # no diagnostic

# error: [invalid-field-lookup] "Model `Guest` has no field `vist` (in lookup `vist__id`)"
Guest.objects.filter(vist__id=1)

# `AbstractUser` and the models it inherits from, `AbstractBaseUser` and `PermissionsMixin`, are all
# abstract, so a user model copies their fields, and multi-table inheritance links it to none of them.
# revealed: (self: Guest, /, *, is_superuser: bool | Combinable = ..., password: str | int | Combinable = ..., last_login: str | date | None | Combinable = ..., username: str | int | Combinable = ..., first_name: str | int | Combinable = ..., last_name: str | int | Combinable = ..., email: str | Combinable = ..., is_staff: bool | Combinable = ..., is_active: bool | Combinable = ..., date_joined: str | date | Combinable = ..., id: int | str | None | Combinable = ..., pk: int | str | None | Combinable = ...) -> None
reveal_type(Guest.__init__)

# error: [missing-attribute] "Object of type `Guest` has no attribute `abstractuser_ptr`"
Guest().abstractuser_ptr

# error: [unknown-argument] "Argument `abstractbaseuser_ptr_id` does not match any known parameter"
Guest(abstractbaseuser_ptr_id=1)

# error: [invalid-field-lookup] "Model `Guest` has no field `permissionsmixin_ptr`"
Guest.objects.filter(permissionsmixin_ptr=1)
```

### A stub `Meta` whose class inherits `abstract`

What a stub leaves unsaid is read from the class it describes, and that class finds a name its body
doesn't bind on its own bases, not on those the stub gives. Here the runtime `Base.Meta` inherits
`abstract = True` from a mixin a model may also take as its `Meta`, which would reset it, so whether
`Base` is abstract can't be told: whether it keeps its `Meta` is not reported, and neither is a link
to it.

`lib/models.pyi`:

```pyi
from typing import ClassVar
from django.db import models

class Base(models.Model):
    title: models.CharField[str, str]

    class Meta:
        abstract: ClassVar[bool]
```

`lib/models.py`:

```py
from django.db import models

class _AbstractMeta:
    abstract = True

class Base(models.Model):
    title = models.CharField(max_length=10)

    class Meta(_AbstractMeta):
        pass
```

```py
from django.db import models
from lib.models import Base

class Kid(Base):
    class Meta(Base.Meta):  # no diagnostic
        ordering = ["title"]

class Lid(Base):
    pass

def _(lid: Lid):
    reveal_type(lid.base_ptr)  # revealed: Unknown
```

### Models a module makes wherever their class statements are

django registers every model class python creates, wherever its class statement is and whatever name
ends up bound to it: a model in another class's body, and one whose name the module deletes later,
declare their relations all the same, and a model nested in a class body is created when that body
runs. A model a function makes is created only if the function is called, so the accessor its
relation adds may or may not exist, but its own `Meta` is still read: its relation is named
`visits`, and no other name.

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

class Club(models.Model):
    name = models.CharField(max_length=10)

class Holder:
    class Member(models.Model):
        club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="members")

class Guest(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="guests")

del Guest

class Lamp(models.Model):
    club = models.ForeignKey(
        Club,
        on_delete=models.CASCADE,
        related_name="lamps" if Club.members is not None else "no",
    )

def make_visit():
    class Visit(models.Model):
        club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="visits")

        class Meta:
            ordering = ["club"]

    return Visit

def _(club: Club):
    club.members  # no diagnostic
    club.guests  # no diagnostic
    club.visits  # no diagnostic
    Club.objects.filter(members__id=1, guests__id=1, lamps__id=1)  # no diagnostic

    # error: [invalid-field-lookup] "Model `Club` has no field `no` (in lookup `no__id`)"
    Club.objects.filter(no__id=1)

    # error: [missing-attribute] "Object of type `Club` has no attribute `nope`"
    club.nope
```

### A relation to a model named by a string

A string names its model by app label and name, as django's app registry resolves it; a name without
a label is a model of the declaring model's own app.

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

class Shelf(models.Model):
    name = models.CharField(max_length=100)

class Item(models.Model):
    name = models.CharField(max_length=100)
    shelf = models.ForeignKey("Shelf", on_delete=models.CASCADE, related_name="items")

Shelf.objects.filter(items__name="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Item` has no field `nme` (in lookup `items__nme`)"
Shelf.objects.filter(items__nme="x")

# error: [invalid-field-lookup] "Model `Shelf` has no field `itemz` (in lookup `itemz__name`)"
Shelf.objects.filter(itemz__name="x")
```

### A relation whose target can't be resolved

A string that names no model the app registry holds may point at any model, so its query name is not
reported, and neither is anything after it.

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

class Shelf(models.Model):
    name = models.CharField(max_length=100)

class Item(models.Model):
    name = models.CharField(max_length=100)
    # error: [invalid-model-definition] "Field defines a relation with model `elsewhere.Shelf`, whose app `elsewhere` isn't installed"
    shelf = models.ForeignKey("elsewhere.Shelf", on_delete=models.CASCADE, related_name="items")

Shelf.objects.filter(items__name="x")  # no diagnostic
Shelf.objects.filter(items__nme="x")  # no diagnostic

# error: [invalid-field-lookup] "Model `Shelf` has no field `itemz` (in lookup `itemz__name`)"
Shelf.objects.filter(itemz__name="x")
```

## A concrete model's `Meta`

django's `ModelBase` takes a model's `Meta` out of the class body and reads the model's options from
it, so a concrete model has no `Meta` attribute of its own, and its `Meta` overrides nothing it
inherits.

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

# A `Meta` inheriting the abstract parent's makes a concrete model too: django has reset that `Meta`'s
# `abstract` by then.
class Bin(Stamped):
    class Meta(Stamped.Meta):  # no diagnostic
        ordering = ["-id"]

# Reading `Meta` off a concrete model finds what its bases leave: an abstract model's `Meta`, whose
# `abstract` django has reset, or nothing at all.
reveal_type(Shelf.Meta.abstract)  # revealed: bool

# error: [missing-attribute] "Class `Restaurant` has no attribute `Meta`"
Restaurant.Meta

# error: [missing-attribute] "Class `Place` has no attribute `Meta`"
Place.Meta

# An abstract model gets its `Meta` back as an attribute, for the models inheriting from it to inherit
# its options from, so a `Meta` there is checked as any nested class replacing an inherited one is.
class Archived(Stamped):
    class Meta:  # error: [incompatible-attribute-override]
        abstract = True

# `ModelBase` pops a `Meta` only from a class with a base that is an instance of `ModelBase` in turn.
# Any other class it is the metaclass of, `Model` itself among them, is made as `type` makes any
# other.
from django.db.models.base import ModelBase

class Registry(metaclass=ModelBase):
    class Meta:
        app_label = "registry"

reveal_type(Registry.Meta)  # revealed: <class 'Meta'>

# A class inheriting from such a class has a base that is an instance of `ModelBase`, so its `Meta` is
# popped, model or not.
class Root(metaclass=ModelBase):
    pass

class Entry(Root):
    class Meta:
        app_label = "registry"

# error: [missing-attribute] "Class `Entry` has no attribute `Meta`"
Entry.Meta

# A `Meta` whose `abstract` is computed from its other options is read like any other: here it is
# false, so django registers the model, checks its `ordering`, and pops its `Meta`.
class Shop(models.Model):
    name = models.CharField(max_length=100)

    class Meta:
        # error: [invalid-field-lookup] "Model `Shop` has no field `nme` (in `ordering`)"
        ordering = ["nme"]
        abstract = ordering is None

# error: [missing-attribute] "Class `Shop` has no attribute `Meta`"
Shop.Meta

# A model whose abstractness can't be told may or may not keep its `Meta`, so whether that `Meta`
# overrides anything can't be told either, and nothing is reported: one whose `Meta` inherits
# `abstract = True` from a class that may have been the `Meta` of another abstract model, and reset
# there, or one whose `abstract` has no known truth value.
class AbstractMeta:
    abstract = True

class Draft(Stamped):
    class Meta(AbstractMeta):  # no diagnostic
        ordering = ["created"]

def is_abstract() -> bool:
    return True

class Undecided(Stamped):
    class Meta:  # no diagnostic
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

## A type test in an option of a `.by` model

A type test such as `is` or `cast!` in an option is read as the class statement runs, as every
option is. Whether `make()` gives an `int` can't be told, so neither model is known to be abstract
or concrete, and the accessors their relations may add are not reported.

```by
from django.db import models

def make() -> object:
    return 1

class Club(models.Model):
    name = models.CharField(max_length=10)

class Member(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="members")

    class Meta:
        abstract = make() is int

class Kid(models.Model):
    club = models.ForeignKey(Club, on_delete=models.CASCADE, related_name="kids")

    class Meta:
        abstract = (make() cast! int) == 0

def _():
    Club().members  # no diagnostic
    Club().kids  # no diagnostic
```

## A name a model's `Meta` binds that isn't an option

django takes the options of a model's `Meta` from the names its body binds, and raises `TypeError`
as it creates the model, abstract or not, for a name that doesn't begin with `_` and isn't one of
the options of the installed django. `index_together` stopped being one in django 5.1.

```py
from django.db import models

class Book(models.Model):
    title = models.CharField(max_length=100)

    class Meta:
        verbose_name = "book"  # ok
        ordering: list[str] = ["title"]  # ok
        _note = "not read"  # ok
        verbose_nam = "book"  # snapshot: invalid-model-definition
        # error: [invalid-model-definition] "`class Meta` got invalid attribute `index_together`"
        index_together = [("title",)]

        # error: [invalid-model-definition] "`class Meta` got invalid attribute `describe`"
        def describe(self) -> str:
            return "book"

class Stamped(models.Model):
    class Meta:
        abstract = True
        # error: [invalid-model-definition] "`class Meta` got invalid attribute `colour`"
        colour = "red"
```

```snapshot
error[invalid-model-definition]: `class Meta` got invalid attribute `verbose_nam`
  --> src/mdtest_snippet.py:10:9
   |
10 |         verbose_nam = "book"  # snapshot: invalid-model-definition
   |         ^^^^^^^^^^^
info: django raises `TypeError` for it as it creates the model `Book`
```

A name a branch may leave unbound may not be there, a name the `Meta` inherits is not in its own
namespace, and the `Meta` of a class that isn't a model is never read.

```py
import os

from django.db import models

class Options:
    stray = 1

class Book(models.Model):
    class Meta(Options):
        if os.environ.get("EXTRA") is not None:
            extra = 1

class Plain:
    class Meta:
        anything = 1
```

## Model `Meta.ordering`

`Meta.ordering` holds `order_by` syntax — a leading `-` and the `?` sentinel are both legal. Django
resolves it at import time and reports a bad entry as `models.E015`; the stubs type it as plain
`list[str]`, so ty resolves each literal entry against the model declaring the `Meta`.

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

# django checks the ordering of the models it registers, which an abstract model is not, so an
# abstract model's ordering may name a field only the models inheriting it have.
class Stamped(models.Model):
    class Meta:
        abstract = True
        ordering = ["id"]  # no diagnostic
```

## The `Meta` options of an abstract model

A model inheriting an abstract model's `Meta` reads its options, so django checks them on that
model, where a name may be a field only the inheriting model declares:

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

class Dated(models.Model):
    day = models.DateField()

    class Meta:
        abstract = True
        # error: [invalid-field-lookup] "Model `Entry` has no field `dayy` (in `ordering`)"
        ordering = ["-day", "title", "-dayy"]

class Entry(Dated):
    title = models.CharField(max_length=100)

class Tagged(models.Model):
    class Meta:
        abstract = True
        ordering = ["tag"]  # no diagnostic

# a `Meta` of its own that doesn't derive from the abstract model's takes none of its options
class Label(Tagged):
    class Meta:
        ordering = ["id"]
```

## `Meta.ordering` refusals

Nothing is reported when the list cannot be read exhaustively, when the `Meta` belongs to something
that is not a model, or when `ordering` is written outside a `Meta`.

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

## Field names in a model's indexes and constraints

Django's system checks resolve each field name of `Meta.indexes`, `Meta.unique_together` and the
`UniqueConstraint`s of `Meta.constraints` among the fields the model declares and their attnames,
reporting a name that is none of them as `models.E012` and a many-to-many field as `models.E013`.
The stubs type the names as plain `str`, so ty resolves each literal one against the model.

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
from django.db import models
from django.db.models.functions import Lower

class Author(models.Model):
    name = models.CharField(max_length=100)

    class Meta:
        constraints = [
            # a reverse relation is no field of the model's own
            # error: [invalid-field-lookup] "Model `Author` has no field `book` (in `constraints`)"
            models.UniqueConstraint(fields=["name", "book"], name="reverse"),
        ]

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    tags = models.ManyToManyField(Author, related_name="tagged")

    class Meta:
        indexes = [
            models.Index(fields=["-title", "author_id"], include=["author"], name="ok"),
            # error: [invalid-field-lookup] "Model `Book` has no field `nope` (in `indexes`)"
            models.Index(Lower("nope"), name="lower"),
            # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `indexes`)"
            models.Index(fields=["titel"], name="typo"),
        ]
        unique_together = [
            ("title", "author"),
            # error: [invalid-field-lookup] "`unique_together` can't name the many-to-many field `tags` of model `Book`"
            ("title", "tags"),
        ]
        constraints = [
            models.CheckConstraint(condition=models.Q(title="x"), name="check"),
            # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `constraints`)"
            models.UniqueConstraint(fields=["titel"], name="unique"),
        ]
```

## Field names in the expressions of a model's indexes and constraints

the checks read the fields an index's or a constraint's expressions refer to as well, each by the
first name of its path: an `F()`, a string an `Index` or a `UniqueConstraint` is given in place of
`fields`, and a lookup of the `Q` a `CheckConstraint` or a `UniqueConstraint` is given as its
`condition`. a constraint refuses a path going on through a relation to a field of another model
(`models.E041`), where an index reads the relation alone, and a condition that is no `Q` isn't read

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
from django.db import models
from django.db.models import F, Q
from django.db.models.functions import Lower
from django.db.models.lookups import GreaterThan

class Book(models.Model):
    title = models.CharField(max_length=100)

class Shelf(models.Model):
    place = models.CharField(max_length=100)
    book = models.ForeignKey(Book, on_delete=models.CASCADE)
    books = models.ManyToManyField(Book, related_name="shelved")

    class Meta:
        indexes = [
            models.Index(Lower("place"), F("book__titel"), name="shelf_place"),  # ok
            # error: [invalid-field-lookup] "Model `Shelf` has no field `plac` (in `indexes`)"
            models.Index("plac", name="shelf_name"),
        ]
        constraints = [
            models.CheckConstraint(condition=Q(place__startswith="a") | Q(book__in=[1]), name="shelf_check"),  # ok
            models.UniqueConstraint(Lower("place"), "book", condition=Q(pk__gt=0), name="shelf_unique"),  # ok
            models.CheckConstraint(condition=GreaterThan(F("plac"), 0), name="shelf_lookup"),  # ok
            # error: [invalid-field-lookup] "Model `Shelf` has no field `plac` (in `constraints`)"
            models.CheckConstraint(condition=~Q(plac="a"), name="shelf_typo"),
            # error: [invalid-field-lookup] "`constraints` can't refer to the joined field `book__title` of model `Shelf`"
            models.CheckConstraint(condition=Q(book__title="a"), name="shelf_joined"),
            # error: [invalid-field-lookup] "`constraints` can't name the many-to-many field `books` of model `Shelf`"
            models.UniqueConstraint(Lower("books"), name="shelf_books"),
            # error: [invalid-field-lookup] "Model `Shelf` has no field `plac` (in `constraints`)"
            models.UniqueConstraint(fields=["place"], condition=Q(place=F("plac")), name="shelf_partial"),
        ]
```

## Choices

### Display methods

The `choices` parameter can be used to map the actual stored values for a field to human-readable
labels. Django adds `get_<field>_display()` methods for fields that have `choices` defined:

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

# An explicit `name` determines the names of generated methods, overriding the assignment name:
reveal_type(article.get_access_display())  # revealed: str

# A `get_<field>_display()` method for the original field name is not available.
article.get_visibility_display()  # error: [missing-attribute]
```

### Fields without choices

A field declared without `choices`, or with `choices=None`, gets no such method:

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

class Article(models.Model):
    STATUS = [("d", "Draft"), ("p", "Published")]
    status = models.CharField(max_length=1, choices=STATUS)
    title = models.CharField(max_length=100)
    summary = models.CharField(max_length=100, choices=None)

article = Article.objects.get(pk=1)
reveal_type(article.get_status_display())  # revealed: str

# error: [missing-attribute] "Object of type `Article` has no attribute `get_title_display`"
article.get_title_display()

# error: [missing-attribute] "Object of type `Article` has no attribute `get_summary_display`"
article.get_summary_display()
```

## Date navigation

Django adds `get_next_by_<field>()` and `get_previous_by_<field>()` methods for date fields that do
not have `null=True`. These methods return the next/previous instance of the corresponding model
when ordered by that specific date field:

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
from django.db import models

class Article(models.Model):
    published = models.DateField()
    updated = models.DateTimeField()
    reviewed = models.DateField(null=True)

def _(article: Article):
    reveal_type(article.get_next_by_published())  # revealed: Article
    reveal_type(article.get_previous_by_published())  # revealed: Article

    # Date fields with `null=True` do not generate these methods.
    article.get_next_by_reviewed()  # error: [missing-attribute]
    article.get_previous_by_reviewed()  # error: [missing-attribute]

# `DateTimeField` also generates these methods:
def _(article: Article):
    reveal_type(article.get_next_by_updated())  # revealed: Article
    reveal_type(article.get_previous_by_updated())  # revealed: Article

# Keyword arguments filter the candidate instances:
def _(article: Article):
    reveal_type(article.get_next_by_published(published__year=2026))  # revealed: Article
    reveal_type(article.get_previous_by_published(published__year=2026))  # revealed: Article

# These methods return `Self`, so when invoked on subclasses, we get back instances of the subclass:
class NewsArticle(Article):
    pass

def _(article: NewsArticle):
    reveal_type(article.get_next_by_published())  # revealed: NewsArticle
    reveal_type(article.get_previous_by_published())  # revealed: NewsArticle
    reveal_type(Article.get_next_by_published(article))  # revealed: NewsArticle
    reveal_type(Article.get_previous_by_published(article))  # revealed: NewsArticle
```

## Abstract models

### Basic

An abstract model provides reusable fields without creating its own database table. Its concrete
subclasses receive an integer primary key unless they declare or inherit an explicit primary key.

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

class AbstractBook(models.Model):
    title = models.CharField(max_length=200)

    class Meta:
        abstract = True

class Ebook(AbstractBook):
    file_size = models.IntegerField()

class Book(AbstractBook):
    isbn = models.CharField(max_length=13, primary_key=True)

def _(abstract: AbstractBook, ebook: Ebook, book: Book):
    # Abstract models do not have an automatic primary key.
    abstract.id  # error: [missing-attribute]

    # Concrete models without an explicit primary key have an automatic integer key.
    reveal_type(ebook.id)  # revealed: int
    reveal_type(ebook.pk)  # revealed: int
    reveal_type(ebook.title)  # revealed: str
    reveal_type(ebook.file_size)  # revealed: int

    # The explicit ISBN primary key prevents an automatic `id`.
    book.id  # error: [missing-attribute]
    reveal_type(book.pk)  # revealed: str
    reveal_type(book.title)  # revealed: str
    reveal_type(book.isbn)  # revealed: str
```

### Annotated abstract setting

A bare annotation for `Meta.abstract` does not make a model abstract.

```py
from django.db import models

class Book(models.Model):
    class Meta:
        abstract: bool

def _(book: Book):
    reveal_type(book.id)  # revealed: int
    reveal_type(book.pk)  # revealed: int
```

When an assignment follows the annotation, its value determines whether the model is abstract.

```py
class AbstractBook(models.Model):
    class Meta:
        abstract: bool
        abstract = True

def _(abstract: AbstractBook):
    abstract.id  # error: [missing-attribute]
```

### Inherited Meta configuration

Django resets an abstract model's `Meta.abstract` to `False`. A child that subclasses this `Meta` is
concrete unless it explicitly sets `abstract = True` again.

```py
from django.db import models

class AbstractBook(models.Model):
    class Meta:
        abstract = True

class NotAbstract(AbstractBook):
    class Meta(AbstractBook.Meta):
        ordering = ["id"]

class Abstract(AbstractBook):
    class Meta(AbstractBook.Meta):
        abstract = True

def _(not_abstract: NotAbstract, abstract: Abstract):
    # concrete models have an automatic primary key
    not_abstract.id

    # abstract models do not:
    abstract.id  # error: [missing-attribute]
```

A model can replace the inherited `Meta` with a new nested class. `ModelBase` takes `Meta` out of
the namespace of a model that isn't abstract, so even a `Meta` that isn't a class overrides nothing.

```py
class Book(AbstractBook):
    class Meta:  # ok
        ordering = ["id"]

class InvalidBook(AbstractBook):
    Meta: int = 0  # ok
```

Configuration inherited from an ordinary class may have been reset: any model may have bound that
class as its own `Meta`, and if that model was abstract, Django set the class's `abstract` to
`False`. Whether the model is abstract can't be told, so it keeps the automatic primary key a
concrete model has.

```py
class Options:
    abstract = True

class InheritedAbstract(models.Model):
    class Meta(Options):
        pass

def _(abstract: InheritedAbstract):
    reveal_type(abstract.id)  # revealed: int
```

### Multiple inheritance

An abstract base without a primary key does not shadow an inherited `id`, regardless of the base
class order. Regression test for <https://github.com/astral-sh/ty/issues/4822>.

```py
from uuid import uuid4
from django.db import models

class AbstractHasTitle(models.Model):
    title = models.CharField(max_length=200)

    class Meta:
        abstract = True

class AbstractHasId(models.Model):
    id = models.UUIDField(primary_key=True, default=uuid4)

    class Meta:
        abstract = True

# each abstract base keeps its own `Meta` as an attribute, and the two are unrelated classes
# error: [incompatible-attribute-override] "Incompatible inherited attribute `Meta`"
class Book1(AbstractHasTitle, AbstractHasId):
    pass

# error: [incompatible-attribute-override] "Incompatible inherited attribute `Meta`"
class Book2(AbstractHasId, AbstractHasTitle):
    pass

def _(book1: Book1, book2: Book2):
    reveal_type(book1.id)  # revealed: UUID
    reveal_type(book1.pk)  # revealed: UUID
    reveal_type(book1.title)  # revealed: str

    reveal_type(book2.id)  # revealed: UUID
    reveal_type(book2.pk)  # revealed: UUID
    reveal_type(book2.title)  # revealed: str
```

### A field a child removes

django copies an abstract model's fields to a model inheriting it only where neither the model's
body nor a class before the abstract model in its mro binds the name, so `title = None` removes the
inherited field: the model has no `title` to look up or construct with, and may annotate one.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["main", "removals", "concrete", "users", "declared", "replaced"]
```

`main.py`:

```py
from django.db import models
from django.db.models import Value

class Titled(models.Model):
    title = models.CharField(max_length=100)
    kept = models.CharField(max_length=100)

    class Meta:
        abstract = True

class Untitled(Titled):
    title = None

Untitled.objects.annotate(title=Value("x"))  # ok
Untitled(kept="x")  # ok

# error: [invalid-field-lookup] "Model `Untitled` has no field `title`"
Untitled.objects.filter(title="x")

# error: [unknown-argument] "Argument `title` does not match any known parameter"
Untitled(title="x")

# error: [invalid-field-lookup] "The annotation `kept` conflicts with a field of model `Untitled`"
Untitled.objects.annotate(kept=Value("x"))
```

A method of the model's, an attribute of a class before the abstract model in its mro, and the same
removal in an abstract model in between do the same. A bare annotation binds nothing, so it doesn't.

`removals.py`:

```py
from django.db import models

from main import Titled

class Undated:
    title = None

class Method(Titled):
    def title(self) -> str:  # ok
        return ""

class MixinFirst(Undated, Titled):
    pass

class MixinAfter(Titled, Undated):
    pass

class Annotated(Titled):
    title: str  # error: [incompatible-mutable-override]

class AbstractUntitled(Titled):
    title = None

    class Meta(Titled.Meta):
        abstract = True

class Grandchild(AbstractUntitled):
    pass

class Retitled(AbstractUntitled):
    title = models.CharField(max_length=100)

# error: [invalid-field-lookup] "Model `Method` has no field `title`"
Method.objects.filter(title="x")

# error: [invalid-field-lookup] "Model `MixinFirst` has no field `title`"
MixinFirst.objects.filter(title="x")

# error: [invalid-field-lookup] "Model `Grandchild` has no field `title`"
Grandchild.objects.filter(title="x")

MixinAfter.objects.filter(title="x")  # ok
Annotated.objects.filter(title="x")  # ok
Retitled.objects.filter(title="x")  # ok
```

A concrete parent's field is not copied but reached through the link to the parent, so binding its
name in the child removes nothing.

`concrete.py`:

```py
from django.db import models

from main import Titled

class Post(models.Model):
    title = models.CharField(max_length=100)

class Repost(Post):
    title = None

class PostThenTitled(Post, Titled):
    pass

Repost.objects.filter(title="x")  # ok
Repost(title="x")  # ok
PostThenTitled.objects.filter(title="x")  # ok
```

A user model removing a field of `AbstractUser`'s, or one `AbstractUser` copies from
`AbstractBaseUser`, does the same, though django-stubs declare those fields with no value.

`users.py`:

```py
from django.contrib.auth.models import AbstractUser

class EmailUser(AbstractUser):
    username = None
    last_login = None

class User(AbstractUser):
    pass

EmailUser(password="x")  # ok
User(username="x", last_login=None)  # ok

# error: [invalid-field-lookup] "Model `EmailUser` has no field `username`"
EmailUser.objects.filter(username="x")

# error: [unknown-argument] "Argument `last_login` does not match any known parameter"
EmailUser(last_login=None)
```

What is removed is told by the value bound, not the type the name is declared with: an inherited
field declared on the attribute is still removed by a value that isn't a field.

`declared.py`:

```py
from django.db import models

class Declared(models.Model):
    title: "models.CharField[str, str]" = models.CharField(max_length=100)

    class Meta:
        abstract = True

class Undeclared(Declared):
    title = None  # error: [invalid-assignment]

# error: [invalid-field-lookup] "Model `Undeclared` has no field `title`"
Undeclared.objects.filter(title="x")
```

A model binding another field to the name has that field in place of the abstract model's, so the
binding overrides nothing the abstract model binds, whichever field class it is. A field of a
concrete parent's is not replaced, and django raises a `FieldError` for one the model declares of
the same name.

`replaced.py`:

```py
from django.contrib.auth.models import AbstractUser
from django.db import models

from concrete import Post
from main import Titled

class Renumbered(Titled):
    title = models.IntegerField()  # ok

class NumberedUser(AbstractUser):
    username = models.IntegerField(unique=True)  # ok

class Clash(Post):
    title = models.IntegerField()  # error: [incompatible-attribute-override]

reveal_type(Renumbered().title)  # revealed: int
Renumbered.objects.filter(title=1)  # ok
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
unwraps a single field). `values_list()` with no fields and any non-literal field fall back to the
stub type.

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
reveal_type(Author.objects.values_list())  # revealed: QuerySet[Author, Any]
```

A row of `values_list(named=True)` is an instance of the named tuple class `Row` django makes of the
names of its fields, each column typed as the row of a plain `values_list()` types it:

```py
row = Book.objects.values_list("title", "author__name", named=True).get()
reveal_type(row)  # revealed: Row
reveal_type(row.title)  # revealed: str
reveal_type(row.author__name)  # revealed: str
reveal_type(row[0])  # revealed: str

# error: [missing-attribute] "Object of type `Row` has no attribute `name`"
row.name
```

Django makes one class of each set of names, so two calls that select the same fields give rows of
the same class, and a queryset of them combines with another:

```py
titled = Book.objects.values_list("title", named=True)
titled | Book.objects.values_list("title", named=True)  # ok
```

A field given twice is renamed by django, and a field that isn't a literal leaves the columns
unknown, so those rows fall back to the stub type:

```py
reveal_type(Book.objects.values_list("title", "title", named=True))  # revealed: QuerySet[Book, Any]

def named(field: str):
    reveal_type(Book.objects.values_list(field, named=True))  # revealed: QuerySet[Book, Any]
```

`values_list()` raises a `TypeError` for `flat` given with `named`, and for `flat` given more than
one field:

```py
Author.objects.values_list("name", flat=True, named=False)  # ok
Author.objects.values_list("name", flat=True, named=True)  # error: [invalid-field-lookup]
Author.objects.values_list("name", "age")  # ok
Author.objects.values_list("name", "age", flat=True)  # error: [invalid-field-lookup]
Author.objects.filter(age=1).values_list("name", "age", flat=True)  # error: [invalid-field-lookup]

def fields(names: list[str], flat: bool):
    Author.objects.values_list(*names, flat=True)  # ok
    Author.objects.values_list("name", "age", flat=flat)  # ok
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

`conf/urls.py`:

```py
urlpatterns = []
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

`conf/urls.py`:

```py
urlpatterns = []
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

## A setting django requires to be a list or a tuple

django's `Settings` raises `ImproperlyConfigured` as it loads the settings module where a setting
its `tuple_settings` names holds anything but a list or a tuple. The value is reported at the
assignment that gives it.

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

ALLOWED_HOSTS = "*"  # snapshot: invalid-setting-value
# error: [invalid-setting-value] "Setting `LOCALE_PATHS` must be a list or a tuple"
LOCALE_PATHS = BASE_DIR / "locale"
INSTALLED_APPS = ["django.contrib.auth"]  # ok
SECRET_KEY_FALLBACKS = ()  # ok
# a name django doesn't require a list of is the project's own setting
HOSTS = "*"  # ok

# django never sees a value a later assignment replaces
TEMPLATE_DIRS = "templates"  # ok
TEMPLATE_DIRS = ["templates"]
```

```snapshot
error[invalid-setting-value]: Setting `ALLOWED_HOSTS` must be a list or a tuple
 --> src/conf/settings.py:5:17
  |
5 | ALLOWED_HOSTS = "*"  # snapshot: invalid-setting-value
  |                 ^^^ this is a `str`
info: django raises `ImproperlyConfigured` as it loads the settings
```

## A url setting that doesn't end with a slash

django's system checks refuse a `STATIC_URL` or `MEDIA_URL` that is not empty and doesn't end with a
slash as `urls.E006`, which stops `manage.py`'s commands.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
STATIC_URL = "static"  # snapshot: invalid-setting-value
MEDIA_URL = "https://cdn.example.com/media/"  # ok
```

```snapshot
error[invalid-setting-value]: Setting `STATIC_URL` must end with a slash
 --> src/settings.py:1:14
  |
1 | STATIC_URL = "static"  # snapshot: invalid-setting-value
  |              ^^^^^^^^
info: django's system checks refuse it as `urls.E006`
```

## A url setting whose check is silenced

django drops the messages of a check `SILENCED_SYSTEM_CHECKS` names, so a url without its slash is
reported only where the setting certainly doesn't name `urls.E006`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
STATIC_URL = "static"  # ok
SILENCED_SYSTEM_CHECKS = ["urls.E006"]
```

## A url setting whose check may be silenced

A `SILENCED_SYSTEM_CHECKS` whose checks can't all be told may name `urls.E006`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
import os

STATIC_URL = "static"  # ok
SILENCED_SYSTEM_CHECKS = os.environ.get("SILENCED_SYSTEM_CHECKS", "").split(",")
```

## A user model setting django can't split

django's `AuthConfig.ready` reads the user model through `get_user_model()`, which raises
`ImproperlyConfigured` where `AUTH_USER_MODEL` isn't of the form `app_label.model_name`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.auth", "django.contrib.contenttypes"]
AUTH_USER_MODEL = "User"  # snapshot: invalid-setting-value
```

```snapshot
error[invalid-setting-value]: Setting `AUTH_USER_MODEL` must be of the form `app_label.model_name`
 --> src/settings.py:2:19
  |
2 | AUTH_USER_MODEL = "User"  # snapshot: invalid-setting-value
  |                   ^^^^^^
info: django raises `ImproperlyConfigured` as it sets up `django.contrib.auth`
```

## A user model setting where `django.contrib.auth` isn't installed

Nothing reads `AUTH_USER_MODEL` as django is set up without `django.contrib.auth`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.contenttypes"]
AUTH_USER_MODEL = "User"  # ok
```

## A user model setting where a config inheriting `AuthConfig` is installed

A config class of the project's that inherits django's `AuthConfig` inherits the `ready` that reads
the user model.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.settings")
```

`conf/__init__.py`:

```py
```

`conf/apps.py`:

```py
from django.contrib.auth.apps import AuthConfig

class AccountsConfig(AuthConfig):
    pass
```

`conf/settings.py`:

```py
INSTALLED_APPS = ["conf.apps.AccountsConfig", "django.contrib.contenttypes"]
# error: [invalid-setting-value] "Setting `AUTH_USER_MODEL` must be of the form `app_label.model_name`"
AUTH_USER_MODEL = "User"
```

## A setting given a refused value by a split settings module

A value the settings module takes by `from .base import *` is reported in the module whose
assignment gives it, unless the settings module replaces it.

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
ALLOWED_HOSTS = "*"  # error: [invalid-setting-value] "Setting `ALLOWED_HOSTS` must be a list or a tuple"
INSTALLED_APPS = "django.contrib.auth"  # ok
```

`conf/local.py`:

```py
from .base import *

INSTALLED_APPS = ["django.contrib.auth"]
```

## A setting a star import leaves out

`from .base import *` brings in only the names `base.__all__` lists, where it lists them, and what
it brings in from a module whose `__all__` can't be told can't be told either.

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
ALLOWED_HOSTS = "*"  # ok
INSTALLED_APPS = "django.contrib.auth"  # error: [invalid-setting-value] "Setting `INSTALLED_APPS` must be a list or a tuple"

__all__ = ["INSTALLED_APPS"]
```

`conf/shared.py`:

```py
import os

LOCALE_PATHS = "locale"  # ok

__all__ = os.environ["SHARED_SETTINGS"].split(",")
```

`conf/local.py`:

```py
from .shared import *
from .base import *
```

## A star import of a package whose `__all__` lists a submodule

`from .parts import *` imports a submodule `parts.__all__` lists where the package binds no such
name.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.settings")
```

`conf/__init__.py`:

```py
```

`conf/parts/__init__.py`:

```py
__all__ = ["hosts", "ALLOWED_HOSTS"]

ALLOWED_HOSTS = "*"  # error: [invalid-setting-value] "Setting `ALLOWED_HOSTS` must be a list or a tuple"
```

`conf/parts/hosts.py`:

```py
```

`conf/settings.py`:

```py
from .parts import *
```

## A setting whose value can't be told

Only a value the settings module certainly holds once it has run is checked. A value read from the
environment, one python may or may not assign, one a function the module calls may replace, and one
an augmented assignment makes are left alone.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
import os

ALLOWED_HOSTS = os.environ.get("ALLOWED_HOSTS", "localhost").split(",")  # ok

if "TRANSLATED" in os.environ:
    LOCALE_PATHS = "locale"  # ok

def configure():
    global TEMPLATE_DIRS
    TEMPLATE_DIRS = ["templates"]

TEMPLATE_DIRS = "templates"  # ok
configure()

SECRET_KEY_FALLBACKS = "old"
SECRET_KEY_FALLBACKS += "-key"  # ok
```

## A setting a named expression rebinds

A named expression at the top of the settings module binds the module's global, as one in a
comprehension there does. A comprehension may run it any number of times, so what that leaves can't
be told.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
ALLOWED_HOSTS = "*"  # ok
(ALLOWED_HOSTS := ["localhost"])

LOCALE_PATHS = "locale"  # ok
if LOCALE_PATHS := ["locale"]:
    pass

TEMPLATE_DIRS = "templates"  # ok
[(TEMPLATE_DIRS := ["templates"]) for _ in range(1)]

# error: [invalid-setting-value] "Setting `SECRET_KEY_FALLBACKS` must be a list or a tuple"
(SECRET_KEY_FALLBACKS := "old")
```

An `elif` test runs only where the tests before it are false, so whether one whose earlier test
can't be told binds its name can't be told either.

```py
import os

INSTALLED_APPS = ["django.contrib.auth"]
if "DEBUG" in os.environ:
    pass
elif INSTALLED_APPS := "django.contrib.auth":  # ok
    pass
```

## A setting a `match` statement rebinds

A pattern binds the names it captures, as a named expression in a guard does, and which case matches
can't be told.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
ALLOWED_HOSTS = "*"  # ok
match ["localhost"]:
    case ALLOWED_HOSTS:
        pass

LOCALE_PATHS = "locale"  # ok
match ["locale"]:
    case [*LOCALE_PATHS]:
        pass

TEMPLATE_DIRS = "templates"  # ok
match ["templates"]:
    case [str()] as TEMPLATE_DIRS:
        pass

SECRET_KEY_FALLBACKS = "old"  # ok
match 1:
    case _ if SECRET_KEY_FALLBACKS := ["old"]:
        pass
```

## A setting assigned under `TYPE_CHECKING`

`TYPE_CHECKING` is false as python runs the settings module, so what a branch it guards assigns
never reaches django.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
import typing
from typing import TYPE_CHECKING

ALLOWED_HOSTS = []
if TYPE_CHECKING:
    ALLOWED_HOSTS = "*"  # ok

LOCALE_PATHS = []
if typing.TYPE_CHECKING:
    LOCALE_PATHS = "locale"  # ok

if TYPE_CHECKING:
    TEMPLATE_DIRS = "templates"  # ok
else:
    TEMPLATE_DIRS = ["templates"]

SECRET_KEY_FALLBACKS = "old" if TYPE_CHECKING else []  # ok
```

## A setting assigned under a `TYPE_CHECKING` of the module's own

A `TYPE_CHECKING` the module binds itself holds what the module gives it, which the checker doesn't
read.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
TYPE_CHECKING = False

ALLOWED_HOSTS = []
if TYPE_CHECKING:
    ALLOWED_HOSTS = "*"  # ok
```

## A check silenced by code in a comprehension

A comprehension's code runs as the settings module runs, and may change what it is given.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
STATIC_URL = "static"  # ok
SILENCED_SYSTEM_CHECKS = []
[SILENCED_SYSTEM_CHECKS.append(check) for check in ["urls.E006"]]
```

## A url setting rebound as the settings module runs

A function the module calls binds a global it declares `global`, and a dict display evaluates each
key before its value.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
URL = "static"

def serve_from_root():
    global URL
    URL = "/static/"

serve_from_root()
STATIC_URL = URL  # ok

ROUTES = {(MEDIA_URL := "media"): (MEDIA_URL := "/media/")}  # ok
```

## A check silenced through a name an `or` picks

What `[] or SILENCED_SYSTEM_CHECKS` gives may be the list `SILENCED_SYSTEM_CHECKS` holds, which a
change through the name it is bound to changes too.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
STATIC_URL = "static"  # ok
SILENCED_SYSTEM_CHECKS = []
CHECKS = [] or SILENCED_SYSTEM_CHECKS
CHECKS.append("urls.E006")
```

## Settings a class body or a function's default may change

A class body runs as its `class` statement does, and a function's default is the object every call
that leaves the argument out is given.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.auth", "django.contrib.contenttypes"]
SILENCED_SYSTEM_CHECKS = []
MEDIA_URL = "media"  # ok
AUTH_USER_MODEL = "User"  # ok

class Checks:
    SILENCED_SYSTEM_CHECKS.append("urls.E006")

def uninstall(app, apps=INSTALLED_APPS):
    apps.remove(app)

uninstall("django.contrib.auth")
```

## A module django doesn't load the settings from

A module that star-imports the settings module is not the module django loads, and neither is a
module the settings module never imports.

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
ALLOWED_HOSTS = ["localhost"]
```

`conf/test_settings.py`:

```py
from .settings import *

ALLOWED_HOSTS = "*"  # ok
```

`conf/other.py`:

```py
INSTALLED_APPS = "django.contrib.auth"  # ok
```

## A dotted path that names nothing

django imports the dotted paths of settings such as `MIDDLEWARE`, `INSTALLED_APPS` and
`WSGI_APPLICATION`, and raises where one names nothing python can import. A path is reported at the
string that gives it, with what can't be found.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.settings")
```

`conf/__init__.py`:

```py
```

`conf/middleware/__init__.py`:

```py
from .timing import Timing

class Tracing:
    def __init__(self, get_response):
        self.get_response = get_response
```

`conf/middleware/timing.py`:

```py
class Timing:
    def __init__(self, get_response):
        self.get_response = get_response
```

`shop/__init__.py`:

```py
```

`shop/apps.py`:

```py
from django.apps import AppConfig

class ShopConfig(AppConfig):
    name = "shop"
```

`conf/settings.py`:

```py
MIDDLEWARE = [
    "django.middleware.security.SecurityMiddleware",  # ok
    "conf.middleware.Timnig",  # snapshot: invalid-setting-value
    "conf.middleware.Timing",  # ok
    "conf.middleware.timing.Timing",  # ok
    "conf.middleware.Tracing",  # ok
    # error: [invalid-setting-value] "Setting `MIDDLEWARE` names `debug_toolbar.middleware.DebugToolbarMiddleware`, which can't be imported"
    "debug_toolbar.middleware.DebugToolbarMiddleware",
    "Timing",  # error: [invalid-setting-value] "Setting `MIDDLEWARE` names `Timing`, which can't be imported"
]
INSTALLED_APPS = [
    "django.contrib.auth",  # ok
    "shop.apps.ShopConfig",  # ok
    "shopp",  # error: [invalid-setting-value] "Setting `INSTALLED_APPS` names `shopp`, which can't be imported"
]
WSGI_APPLICATION = "conf.wsgi.application"  # error: [invalid-setting-value]
ROOT_URLCONF = "conf.url"  # error: [invalid-setting-value] "Setting `ROOT_URLCONF` names `conf.url`, which can't be imported"

# a setting of the project's own isn't one django imports
EXTRA_MIDDLEWARE = ["conf.middleware.Timnig"]  # ok

# django never sees a value a later assignment replaces
DEFAULT_AUTO_FIELD = "django.db.models.BigAutoFieldd"  # ok
DEFAULT_AUTO_FIELD = "django.db.models.BigAutoField"
```

```snapshot
error[invalid-setting-value]: Setting `MIDDLEWARE` names `conf.middleware.Timnig`, which can't be imported
 --> src/conf/settings.py:3:5
  |
3 |     "conf.middleware.Timnig",  # snapshot: invalid-setting-value
  |     ^^^^^^^^^^^^^^^^^^^^^^^^ module `conf.middleware` has no member `Timnig`
info: django raises `ImportError` as it builds its request handler, before it serves a request
```

## A dotted path of a template engine's options

The `OPTIONS` of django's own template backends name context processors, loaders and tag libraries
by path. A backend of another's reads its options as it chooses, so they are left alone.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.settings")
```

`conf/__init__.py`:

```py
```

`conf/backends.py`:

```py
from django.template.backends.django import DjangoTemplates

class Engine(DjangoTemplates):
    pass
```

`conf/settings.py`:

```py
TEMPLATES = [
    {
        "BACKEND": "django.template.backends.django.DjangoTemplates",
        "OPTIONS": {
            "context_processors": [
                "django.template.context_processors.request",  # ok
                # error: [invalid-setting-value] "Setting `TEMPLATES` names `django.template.context_processors.requestt`, which can't be imported"
                "django.template.context_processors.requestt",
            ],
            "libraries": {"extra": "conf.templatetags.extra"},  # error: [invalid-setting-value]
        },
    },
    {
        "BACKEND": "conf.backends.Engine",
        "OPTIONS": {"context_processors": ["django.template.context_processors.requestt"]},  # ok
    },
    {
        "BACKEND": "django.template.backends.django.DjangoTemplatez",  # error: [invalid-setting-value]
        "OPTIONS": {"context_processors": ["django.template.context_processors.requestt"]},  # ok
    },
]
```

## A dotted path a split settings module gives a setting

A path the settings module takes by `from .base import *` is reported in the module that writes it.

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
MIDDLEWARE = [
    # error: [invalid-setting-value] "Setting `MIDDLEWARE` names `django.middleware.common.CommonMiddlewar`, which can't be imported"
    "django.middleware.common.CommonMiddlewar",
]
PASSWORD_HASHERS = ["django.contrib.auth.hashers.PBKDF2PasswordHasherr"]  # ok
```

`conf/local.py`:

```py
from .base import *

PASSWORD_HASHERS = ["django.contrib.auth.hashers.PBKDF2PasswordHasher"]
```

## A dotted path into a module that may bind any name

A module with a module-level `__getattr__`, or one that writes its globals by any name, may hold an
attribute no statement of it binds, so a path into it is left alone.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "conf.settings")
```

`conf/__init__.py`:

```py
```

`conf/lazy.py`:

```py
def __getattr__(name: str) -> type:
    return object
```

`conf/generated.py`:

```py
globals()["Timing"] = object
```

`conf/settings.py`:

```py
MIDDLEWARE = ["conf.lazy.Timing", "conf.generated.Timing"]  # ok
```

## The user model `AUTH_USER_MODEL` names

django-stubs spell the user model as an alias of `AbstractBaseUser` that their mypy plugin refines
to the model `AUTH_USER_MODEL` names. The checker refines it to the model django's app registry
finds by the setting, wherever the stubs spell it: what `get_user_model()` returns, what
`request.user` holds for a logged-in user, what `authenticate()` returns and what the test client's
`force_login()` takes.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = [
    "django.contrib.admin",
    "django.contrib.auth",
    "django.contrib.contenttypes",
    "accounts",
]
AUTH_USER_MODEL = "accounts.Customer"
```

`accounts/__init__.py`:

```py
```

`accounts/models.py`:

```py
from django.contrib.auth.models import AbstractUser
from django.db import models

class Customer(AbstractUser):
    nickname = models.CharField(max_length=20)
```

`accounts/views.py`:

```py
from django.contrib.auth import authenticate, get_user_model
from django.http import HttpRequest
from django.test import Client

from accounts.models import Customer

reveal_type(get_user_model())  # revealed: type[Customer]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: Customer | AnonymousUser
    if request.user.is_authenticated:
        reveal_type(request.user.nickname)  # revealed: str
    else:
        reveal_type(request.user)  # revealed: AnonymousUser
    reveal_type(authenticate(request, username="someone", password="secret"))  # revealed: Customer | None

def _(customer: Customer):
    Client().force_login(customer)  # ok
```

A relation to the user model is written with the setting, which django resolves once every model is
registered, and points at that model.

`accounts/notes.py`:

```py
from django.conf import settings
from django.db import models

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL, on_delete=models.CASCADE)
    editor = models.ForeignKey(settings.AUTH_USER_MODEL, null=True, on_delete=models.SET_NULL, related_name="edited")
    pin = models.OneToOneField(settings.AUTH_USER_MODEL, on_delete=models.CASCADE, related_name="pinned")
    readers = models.ManyToManyField(settings.AUTH_USER_MODEL, related_name="read")

def _(note: Note):
    reveal_type(note.owner)  # revealed: Customer
    reveal_type(note.editor)  # revealed: Customer | None
    reveal_type(note.pin)  # revealed: Customer
    reveal_type(note.readers.get())  # revealed: Customer
    reveal_type(note.owner_id)  # revealed: int
```

The stubs spell the user model in the `Meta` of django's user forms too, where django's own value is
its `User` model.

`accounts/forms.py`:

```py
from django.contrib.auth.forms import UserCreationForm

# TODO: django's is `type[User]`
reveal_type(UserCreationForm.Meta.model)  # revealed: type[Customer]
```

## The default user model

Without an `AUTH_USER_MODEL` of its own, a project's user model is django's default, `auth.User`.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.auth", "django.contrib.contenttypes"]
```

`views.py`:

```py
from django.contrib.auth import get_user_model
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[User]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: User | AnonymousUser
    if request.user.is_authenticated:
        reveal_type(request.user.username)  # revealed: str
```

## The default user model where `django.contrib.auth` isn't installed

django's default `auth.User` is a model of `django.contrib.auth`, and without that app installed it
is no model, so the stubs' types stand.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["django.contrib.contenttypes"]
```

`views.py`:

```py
from django.contrib.auth import get_user_model
from django.http import HttpRequest

reveal_type(get_user_model())  # revealed: type[AbstractBaseUser]

def view(request: HttpRequest):
    reveal_type(request.user)  # revealed: AbstractBaseUser | AnonymousUser
```

## Signal receivers

django's `Signal.connect` raises `ValueError` under `DEBUG` for a receiver that takes no `**kwargs`,
and `send()` passes every receiver `signal=`, `sender=` and the signal's own arguments by keyword.
The `receiver` decorator connects the function it decorates to a signal, or to each of a list of
them:

```py
from django.db import models
from django.db.models.signals import post_delete, post_save
from django.dispatch import Signal, receiver

class Book(models.Model):
    title = models.CharField(max_length=100)

@receiver(post_save, sender=Book)
def on_save(sender: type[Book], instance: Book, **kwargs: object) -> None: ...  # ok
@receiver(post_save, sender=Book)
def on_save_without_kwargs(sender: type[Book], instance: Book) -> None: ...  # snapshot: invalid-signal-receiver
```

```snapshot
error[invalid-signal-receiver]: Signal receiver takes no `**kwargs`
  --> src/mdtest_snippet.py:11:5
   |
11 | def on_save_without_kwargs(sender: type[Book], instance: Book) -> None: ...  # snapshot: invalid-signal-receiver
   |     ^^^^^^^^^^^^^^^^^^^^^^
info: django's `Signal.connect` raises `ValueError` for it under `DEBUG`, and `send()` passes every receiver `signal=`, `sender=` and the signal's arguments by keyword
help: add a `**kwargs` parameter
```

```py
@receiver([post_save, post_delete], sender=Book)
def on_change(sender: type[Book], instance: Book) -> None: ...  # error: [invalid-signal-receiver]

class Handler:
    def handle(self, sender: object) -> None: ...

finished = Signal()

def on_finish(sender: object) -> None: ...
def on_finish_with_kwargs(sender: object, **kwargs: object) -> None: ...

finished.connect(on_finish_with_kwargs)  # ok
# error: [invalid-signal-receiver]
finished.connect(on_finish)
# error: [invalid-signal-receiver]
post_save.connect(receiver=Handler().handle, sender=Book)
```

Nothing is reported for a receiver whose signature can't be told, or a signal whose `connect` isn't
django's:

```py
from typing import Any, Callable

def wrapped(handler: Callable[..., Any]) -> Callable[..., Any]:
    return handler

class Lenient(Signal):
    def connect(
        self, receiver: Callable[..., Any], sender: object = None, weak: bool = True, dispatch_uid: object = None
    ) -> None: ...

lenient = Lenient()

@receiver(post_save)
@wrapped
def on_wrapped(sender: object) -> None: ...  # ok
@receiver(lenient)
def on_lenient(sender: object) -> None: ...  # ok

lenient.connect(on_finish)  # ok
```

## Model fields in a `.by` file

A constructor call infers as `final CharField[…]` in basedpython, so everything a model's fields
drive has to read through the use-site modifier to see the class the call constructs.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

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

## Field names a queryset method takes in a `.by` file

The field names given to a queryset's methods are checked in a `.by` file as in a `.py` one.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    class Meta:
        # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `indexes`)"
        indexes = [models.Index(fields=["titel"])]

# error: [invalid-field-lookup] "Model `Book` has no field `athor` (in `select_related`)"
Book.objects.select_related("athor")

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.update(titel="x")

# error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `bulk_update`)"
Book.objects.bulk_update([], ["titel"])
```

## Names a queryset's chain adds in a `.by` file

The names `annotate()` adds to a queryset are resolved in a `.by` file as in a `.py` one.

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

```by
from django.db import models
from django.db.models import Count

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

Book.objects.annotate(n=Count("author")).order_by("n")  # ok
Book.objects.annotate(n=Count("author")).filter(n__gt=1)  # ok

# error: [invalid-field-lookup] "Model `Book` has no field `titel`"
Book.objects.annotate(n=Count("author")).order_by("titel")

# error: [invalid-field-lookup] "Model `Book` has no field `n`"
Book.objects.annotate(n=Count("author")).only("n")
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

# a segment after a concrete field is a lookup or a transform of the field, as it is for
# `filter(published__nonmember=1970)`
# error: [invalid-field-lookup] "Unsupported lookup `nonmember` for `DateField` or join on the field not permitted (in lookup `published__nonmember`)"
Book.objects.filter(published.nonmember == 1970)
```

## An unknown segment is reported

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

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

`manage.py`:

```py
import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "settings")
```

`settings.py`:

```py
INSTALLED_APPS = ["mdtest_snippet"]
```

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

# error: [invalid-field-lookup] "Value for `age__gt` has type `list[Unknown]`, but `Author` expects `SupportsInt | Buffer | str | ... omitted 3 union elements`"
Author.objects.filter(age > [])
```

## A key in a lookup expression

`pk` and an attname take in a lookup expression what they take as a keyword: `pk` what the key's
field takes, and an attname what the relation it stands for takes, a row included.

```by
from django.db import models
from django.db.models import F

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

def _(row: Author) -> None:
    Author.objects.filter(pk == "3")  # ok
    Author.objects.filter(pk > F("id"))  # ok
    Book.objects.filter(author.pk == "3")  # ok
    Book.objects.filter(author_id == row)  # ok

    # error: [invalid-field-lookup] "Value for `pk` has type `Author`, but `Author` expects `int | str | None | Combinable`"
    Author.objects.filter(pk == row)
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

A lookup or a transform the project registers on `JSONField` is one of these too:

`registered.by`:

```by
from django.db import models

@models.JSONField.register_lookup
class Near(models.Lookup):
    lookup_name = "near"

class Note(models.Model):
    data = models.JSONField()

Note.objects.filter(data["far"] == 1)  # ok

# error: [unresolved-reference] "Name `data` used when not defined"
Note.objects.filter(data["near"] == 1)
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

## Model forms

A model form is configured through a nested `Meta` class. Unlike a model's `Meta`, it stays on the
class, so a `Meta` that doesn't inherit from the `Meta` of a base form is an incompatible override.

```py
from django import forms
from django.contrib.auth.forms import UserCreationForm
from django.contrib.auth.models import User
from django.db import models

class Book(models.Model):
    title = models.CharField(max_length=200)

class BookForm(forms.ModelForm[Book]):
    class Meta:
        model = Book
        fields = ["title"]

class ChildForm(BookForm):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title"]

class SignUpForm(UserCreationForm[User]):
    class Meta:  # error: [incompatible-attribute-override]
        model = User
        fields = ["username"]
```

The `Meta` class of other forms has no special meaning.

```py
class PlainForm(forms.Form):
    class Meta: ...

class ChildPlainForm(PlainForm):
    class Meta: ...  # error: [incompatible-attribute-override]
```

## Completions for generated members

Completions on a model and its instances include the attributes and methods Django generates,
including those inherited from a base model.

```py
from django.db import models
from ty_extensions import static_assert
from ty_extensions._internal import has_member

class Author(models.Model):
    name = models.CharField(primary_key=True)

class Article(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    status = models.CharField(name="state", choices=[("D", "Draft")])
    published = models.DateField()
    reviewed = models.DateField(null=True)

class NewsArticle(Article):
    pass

def _(article: NewsArticle):
    static_assert(has_member(article, "id"))
    static_assert(has_member(article, "pk"))
    static_assert(has_member(article, "author_id"))
    static_assert(has_member(article, "get_state_display"))
    static_assert(has_member(article, "get_next_by_published"))
    static_assert(has_member(article, "get_previous_by_published"))

    static_assert(has_member(Article, "get_state_display"))
    static_assert(has_member(NewsArticle, "author_id"))

    # The display method uses the explicit field name `state`.
    static_assert(not has_member(article, "get_status_display"))

    # Nullable date fields have no navigation methods.
    static_assert(not has_member(article, "get_next_by_reviewed"))

    # `published` is a date field, so it has no foreign key ID.
    static_assert(not has_member(article, "published_id"))

    # `Author` declares its own primary key, so Django doesn't add an automatic `id`.
    static_assert(not has_member(Author, "id"))
```
