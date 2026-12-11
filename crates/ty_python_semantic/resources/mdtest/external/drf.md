# Django REST framework

Types come from the `djangorestframework-stubs` package. drf declares model field paths as
class-body lists of plain strings, so a typo survives the stubs and only fails at runtime — when the
serializer is first built, or when a request asks for that ordering / search / filter. ty resolves
each literal entry against the model the declaring class names.

`missing-type-argument` is put back to its default level here: real drf code subclasses
`ModelSerializer` and `ListAPIView` without writing the type argument, and what the class body says
instead is the subject of half of these tests.

A serializer's own `class Meta:` reports `invalid-attribute-override`: the stubs declare
`ModelSerializer.Meta`, and a nested class that replaces an inherited one without subclassing it is
checked like any other incompatible attribute override (see astral-sh/ty#4711). `Serializer`
declares no `Meta`, so a plain serializer's is not an override.

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = [
    "django==6.0.7",
    "django-stubs==6.0.7",
    "djangorestframework==3.17.2",
    "djangorestframework-stubs==3.17.1",
]

[rules]
missing-type-argument = "ignore"
```

## Serializer `Meta.fields`

Every entry must name something reachable on `Meta.model` — drf builds a read-only property field
for a non-field attribute, so a method, a property, the `pk` alias and an `<fk>_id` attname are all
as valid as a field — or a field the serializer itself declares. `fields = "__all__"` is a sentinel.

```py
from django.db import models
from rest_framework import serializers

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

    def get_absolute_url(self) -> str:
        return ""

class Everything(serializers.ModelSerializer[Book]):
    declared = serializers.CharField(source="title")

    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        # a field, a relation, the pk alias, an attname, a model method, a declared field
        fields = ["title", "author", "pk", "id", "author_id", "get_absolute_url", "declared"]

class AllFields(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = "__all__"

class Reverse(serializers.ModelSerializer[Author]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Author
        # the reverse accessor django synthesizes for `Book.author`
        fields = ["id", "name", "book_set"]

class Typo(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = [
            "title",
            # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `fields`)"
            "titel",
        ]
```

## Serializer `Meta.exclude`

`exclude` is resolved the same way; drf asserts on an entry that matches no model field.

```py
from django.db import models
from rest_framework import serializers

class Book(models.Model):
    title = models.CharField(max_length=100)
    published = models.DateField()

class Fine(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        exclude = ["published"]

class Typo(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        # error: [invalid-field-lookup] "Model `Book` has no field `publshed` (in `exclude`)"
        exclude = ["publshed"]
```

## Serializer refusals

Nothing is reported when the model is not certain: no `Meta.model`, a `Meta.model` that is not a
model, or a list that cannot be read exhaustively.

```py
from django.db import models
from rest_framework import serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class NotAModel: ...

EXTRA = ["nope"]

class NoModel(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        fields = ["nope"]

class WrongModel(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = NotAModel
        fields = ["nope"]

class Dynamic(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["nope", *EXTRA]

class FromAName(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = EXTRA

class PlainSerializer(serializers.Serializer[Book]):
    class Meta:
        model = Book
        fields = ["nope"]
```

## Declared fields

A serializer is itself a `Field`, but drf's `SerializerMetaclass` moves every `Field` a serializer's
body assigns into its `_declared_fields` before the class is created. A declared field is never an
attribute of the serializer, so it can share a name with one of `Field`'s own attributes.

```py
from django.db import models
from rest_framework import serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class BookSerializer(serializers.Serializer[Book]):
    label = serializers.CharField(source="title")  # no diagnostic
    required = serializers.BooleanField()  # no diagnostic
```

Reading a declared field off the serializer finds only what its bases declare under that name.

```py
class TitleSerializer(serializers.Serializer[Book]):
    title = serializers.CharField()

# error: [missing-attribute] "Class `TitleSerializer` has no attribute `title`"
TitleSerializer.title

# error: [missing-attribute] "Object of type `TitleSerializer` has no attribute `title`"
TitleSerializer().title
```

That holds for a declared field the body annotates, and for one that may be either of two fields.

```py
def use_text() -> bool:
    return True

class Annotated(serializers.Serializer[Book]):
    label: serializers.CharField = serializers.CharField()  # no diagnostic

class Either(serializers.Serializer[Book]):
    label = serializers.CharField() if use_text() else serializers.IntegerField()  # no diagnostic

reveal_type(Annotated().label)  # revealed: str | _StrPromise | None
reveal_type(Either().label)  # revealed: str | _StrPromise | None
```

A field the body only annotates is not in the namespace the metaclass is given, so the annotation
declares the attribute as any other does, and is checked against what a base declares for it.

```py
class Base(serializers.Serializer[Book]):
    extra: str = ""

class Sub(Base):
    # error: [incompatible-attribute-override] "Invalid override of attribute `extra`: Type `CharField` is not assignable to inherited type `str`"
    extra: serializers.CharField
```

Anything else the body assigns stays on the class, and is still checked against what a base declares
for it.

```py
class Labelled(serializers.Serializer[Book]):
    # error: [invalid-assignment] "Object of type `Literal[3]` is not assignable to `str | _StrPromise | None`"
    label = 3

class NotASerializer:
    label: str | None = None

class Plain(NotASerializer):
    # error: [invalid-assignment] "Object of type `CharField` is not assignable to `str | None`"
    label = serializers.CharField()

class PlainAnnotated(NotASerializer):
    # error: [incompatible-attribute-override] "Invalid override of attribute `label`: Type `CharField` is not assignable to inherited type `str | None`"
    label: serializers.CharField = serializers.CharField()
```

A binding that may hold something other than a field stays on the class where it does.

```py
class Mixed(serializers.Serializer[Book]):
    # error: [invalid-assignment] "Object of type `CharField | Literal[3]` is not assignable to `str | _StrPromise | None`"
    label = serializers.CharField() if use_text() else 3
```

## Serializer method fields

A `SerializerMethodField` calls a method of its serializer as the serializer serializes an instance,
`get_<field>` unless `method_name=` names another, and drf raises `AttributeError` where the
serializer has none.

```py
from django.db import models
from rest_framework import serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class Shouted(serializers.Serializer[Book]):
    shout = serializers.SerializerMethodField()  # ok

    def get_shout(self, obj: Book) -> str:
        return obj.title.upper()

class Silent(serializers.Serializer[Book]):
    shout = serializers.SerializerMethodField()  # snapshot: invalid-serializer-field
```

```snapshot
error[invalid-serializer-field]: Serializer `Silent` has no method `get_shout` for field `shout`
  --> src/mdtest_snippet.py:14:5
   |
14 |     shout = serializers.SerializerMethodField()  # snapshot: invalid-serializer-field
   |     ^^^^^
info: drf's `SerializerMethodField` calls `get_shout` as the serializer serializes, and raises `AttributeError`
help: define `get_shout` on `Silent`
```

`method_name=` names the method, and the method may come from a base class:

```py
class Named(serializers.Serializer[Book]):
    shout = serializers.SerializerMethodField(method_name="loud")  # ok
    # error: [invalid-serializer-field] "Serializer `Named` has no method `quiet` for field `whisper`"
    whisper = serializers.SerializerMethodField("quiet")
    # `None` is the default name
    # error: [invalid-serializer-field] "Serializer `Named` has no method `get_mumble` for field `mumble`"
    mumble = serializers.SerializerMethodField(method_name=None)

    def loud(self, obj: Book) -> str:
        return obj.title.upper()

class Inherited(Shouted):
    again = serializers.SerializerMethodField(method_name="get_shout")  # ok

class Model(serializers.ModelSerializer[Book]):
    # error: [invalid-serializer-field] "Serializer `Model` has no method `get_shout` for field `shout`"
    shout = serializers.SerializerMethodField()

    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title", "shout"]
```

Nothing is reported where the method may be there, or where drf may never call it: a serializer that
answers any attribute or sets attributes as it is made, a method name that isn't a literal, and a
serializer or field that overrides what calls the method.

```py
def method_name() -> str:
    return "get_shout"

class Answering(serializers.Serializer[Book]):
    shout = serializers.SerializerMethodField()  # ok

    def __getattr__(self, name: str) -> object:
        return None

class Setting(serializers.Serializer[Book]):
    shout = serializers.SerializerMethodField()  # ok

    def __init__(self, *args: object, **kwargs: object) -> None:
        self.get_shout = lambda obj: ""

class Computed(serializers.Serializer[Book]):
    shout = serializers.SerializerMethodField(method_name=method_name())  # ok

class Represented(serializers.Serializer[Book]):
    shout = serializers.SerializerMethodField()  # ok

    def to_representation(self, instance: Book) -> dict[str, str]:
        return {"shout": instance.title.upper()}

class ConstantField(serializers.SerializerMethodField):
    def to_representation(self, value: object) -> str:
        return "constant"

class Constant(serializers.Serializer[Book]):
    shout = ConstantField()  # ok
```

## View filter-backend field lists

`ordering_fields`, `filterset_fields` and `search_fields` are resolved against the model the view's
own `queryset` is a queryset of. `search_fields` entries may carry one of `SearchFilter`'s lookup
prefixes (`^`, `=`, `@`, `$`), and `"__all__"` is a sentinel.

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
from rest_framework import generics

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    published = models.DateField()
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

class Good(generics.ListAPIView[Book]):
    queryset = Book.objects.all()
    ordering_fields = ["published", "author__name"]
    search_fields = ["title", "^title", "=title", "$title", "author__name"]
    filterset_fields = ["title", "author"]

class AllOrdering(generics.ListAPIView[Book]):
    queryset = Book.objects.all()
    ordering_fields = "__all__"

class DictFilterset(generics.ListAPIView[Book]):
    queryset = Book.objects.all()
    filterset_fields = {"title": ["exact", "contains"]}

class Typos(generics.ListAPIView[Book]):
    queryset = Book.objects.all()
    # error: [invalid-field-lookup] "Model `Book` has no field `publishd` (in `ordering_fields`)"
    ordering_fields = ["publishd"]
    # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `search_fields`)"
    search_fields = ["^titel"]
    # error: [invalid-field-lookup] "Model `Book` has no field `nope` (in `filterset_fields`)"
    filterset_fields = {"nope": ["exact"]}

class TypoAcrossRelation(generics.ListAPIView[Book]):
    queryset = Book.objects.all()
    # error: [invalid-field-lookup] "Model `Author` has no field `nome` (in `ordering_fields`)"
    ordering_fields = ["author__nome"]

class Annotated(generics.ListAPIView[Book]):
    queryset = Book.objects.all()
    ordering_fields: list[str] = ["published"]
    # error: [invalid-field-lookup] "Model `Book` has no field `publishd` (in `search_fields`)"
    search_fields: list[str] = ["publishd"]
```

## View refusals

A view whose queryset cannot be traced to a model names nothing to resolve against. drf removed the
`model` attribute in 3.0, so that is not a source either.

```py
from django.db import models
from rest_framework import generics

class Book(models.Model):
    title = models.CharField(max_length=100)

class FromMethod(generics.ListAPIView[Book]):
    ordering_fields = ["nope"]

    def get_queryset(self):
        return Book.objects.all()

class LegacyModelAttribute(generics.ListAPIView[Book]):
    model = Book
    ordering_fields = ["nope"]

class NotAView:
    queryset = Book.objects.all()
    ordering_fields = ["nope"]
```

## View model specialization

drf's bases are generic over the model, but real drf code names it in the class body instead of
writing the type argument. The model the view's own `queryset` is a queryset of is substituted for
the `Unknown` the unparameterized base leaves behind.

```py
from django.db import models
from rest_framework import generics, viewsets

class Book(models.Model):
    title = models.CharField(max_length=100)

class Unparameterized(generics.ListAPIView):
    queryset = Book.objects.all()

class ViewSet(viewsets.ModelViewSet):
    queryset = Book.objects.all()

def f(view: Unparameterized, viewset: ViewSet) -> None:
    reveal_type(view.get_queryset())  # revealed: QuerySet[Book, Book]
    reveal_type(view.get_object())  # revealed: Book
    reveal_type(viewset.get_queryset())  # revealed: QuerySet[Book, Book]
    reveal_type(viewset.get_object())  # revealed: Book
    # the resolved model reaches the queryset's own machinery
    reveal_type(view.get_queryset().first())  # revealed: Book | None
    reveal_type(view.get_queryset().values_list("title", flat=True))  # revealed: QuerySet[Book, str]
```

## An explicit type argument is never contradicted

A view that does write the type argument keeps it: the substitution only ever fills a position that
carries no information today. A `queryset` of another model is reported where it is assigned, since
it does not match the `queryset` the view declares for its own model.

```py
from django.db import models
from rest_framework import generics

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)

class Explicit(generics.ListAPIView[Book]):
    queryset = Book.objects.all()

class Mismatched(generics.ListAPIView[Author]):
    queryset = Book.objects.all()  # error: [invalid-assignment]

def f(explicit: Explicit, mismatched: Mismatched) -> None:
    reveal_type(explicit.get_queryset())  # revealed: QuerySet[Book, Book]
    reveal_type(mismatched.get_queryset())  # revealed: QuerySet[Author, Author]
```

## View serializer specialization

`get_serializer()` builds its result from the `serializer_class` the view names, and
`get_serializer_class()` returns it.

```py
from django.db import models
from rest_framework import generics, serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class BookSerializer(serializers.ModelSerializer):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title"]

class View(generics.ListAPIView):
    queryset = Book.objects.all()
    serializer_class = BookSerializer

def f(view: View) -> None:
    reveal_type(view.get_serializer())  # revealed: BookSerializer
    reveal_type(view.get_serializer_class())  # revealed: type[BookSerializer]
    # `many=` sends drf through `ListSerializer` instead, so nothing is claimed
    reveal_type(view.get_serializer(many=True))  # revealed: BaseSerializer[Unknown]
    reveal_type(view.get_serializer(**{}))  # revealed: BaseSerializer[Unknown]
```

## Serializer model specialization

A `ModelSerializer` names its model in `Meta.model`, so `save()`, `create()` and `update()` return
it. The `Meta` may be inherited.

```py
from django.db import models
from rest_framework import serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class BookSerializer(serializers.ModelSerializer):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title"]

class InheritsMeta(BookSerializer): ...

def f(serializer: BookSerializer, inherits: InheritsMeta, book: Book) -> None:
    reveal_type(serializer.save())  # revealed: Book
    reveal_type(serializer.create({}))  # revealed: Book
    reveal_type(serializer.update(book, {}))  # revealed: Book
    reveal_type(inherits.save())  # revealed: Book
```

## `many=True` at the constructor

drf builds a `ListSerializer` for `many=True`, whose `save()` returns a list. The stubs describe
none of that, so a serializer constructed that way reads as one model — exactly as it already does
when the type argument is written by hand, which is what the two halves of this test show.

```py
from django.db import models
from rest_framework import serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class Resolved(serializers.ModelSerializer):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title"]

class Written(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title"]

reveal_type(Resolved(data=[], many=True).save())  # revealed: Book
reveal_type(Written(data=[], many=True).save())  # revealed: Book
```

## A view's `many=` is visible, so nothing is claimed

The same `many=` reached through the view is an argument of the call, and refuses.

```py
from django.db import models
from rest_framework import generics, serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class BookSerializer(serializers.ModelSerializer):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title"]

class View(generics.ListCreateAPIView):
    queryset = Book.objects.all()
    serializer_class = BookSerializer

def f(view: View) -> None:
    reveal_type(view.get_serializer(data=[], many=True).save())  # revealed: Unknown
```

## Specialization refusals

Nothing is claimed where the class body does not say it plainly: a queryset or serializer built in a
method, a `Meta` that names no model, a plain `Serializer`, or a project's own override of the
method — drf reads nothing from the class body to produce that one.

```py
from django.db import models
from rest_framework import generics, serializers

class Book(models.Model):
    title = models.CharField(max_length=100)

class FromMethod(generics.ListAPIView):
    def get_queryset(self):
        return Book.objects.all()

class NoMeta(serializers.ModelSerializer): ...
class PlainSerializer(serializers.Serializer): ...

class BookSerializer(serializers.ModelSerializer):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ["title"]

class OverridesSerializerClass(generics.ListAPIView):
    queryset = Book.objects.all()
    serializer_class = BookSerializer

    def get_serializer_class(self) -> type[serializers.BaseSerializer]:
        return BookSerializer

def f(
    method: FromMethod,
    no_meta: NoMeta,
    plain: PlainSerializer,
    overrides: OverridesSerializerClass,
) -> None:
    reveal_type(method.get_queryset())  # revealed: Unknown
    reveal_type(method.get_object())  # revealed: Unknown
    reveal_type(no_meta.save())  # revealed: Unknown
    reveal_type(plain.save())  # revealed: Unknown
    reveal_type(overrides.get_serializer())  # revealed: BaseSerializer[Unknown]
```
