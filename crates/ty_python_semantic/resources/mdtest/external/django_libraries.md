# Django libraries that ship no stubs

django-filter and neapolitan ship neither inline annotations nor stubs, so their classes are read
from their source. What they read off a class body is read the way their own code reads it: the
field names a `FilterSet`'s `Meta` and a `CRUDView` give are checked against the model as these
libraries resolve them.

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django==6.0.7", "django-stubs==6.0.7", "django-filter==26.2", "neapolitan==26.1"]
```

## A filterset's fields

`FilterSetMetaclass` makes a filterset's filters as the class is made, from the fields its
`Meta.fields` names, and raises a `TypeError` for a name `Options.get_field` doesn't know, a path
through relations followed. A list may name a filter the filterset declares in place of a field:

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
import django_filters
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    title = models.CharField(max_length=100)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

class BookFilter(django_filters.FilterSet):
    named = django_filters.CharFilter(field_name="author__name")

    class Meta:
        model = Book
        fields = ["title", "author__name", "named"]  # ok

class TypoFilter(django_filters.FilterSet):
    class Meta:
        model = Book
        # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Author` has no field `nme` (in `fields`)"
        fields = ["titel", "author__nme"]
```

A declared filter is one of the filterset's `declared_filters`: a filter its own body binds, or,
where its body binds the name to nothing else, one a base declares. Any other attribute, `qs`,
`form` and a method among them, is no filter:

`declared.py`:

```py
import django_filters

from mdtest_snippet import Book

class BaseFilter(django_filters.FilterSet):
    named = django_filters.CharFilter(field_name="author__name")

class InheritedFilter(BaseFilter):
    class Meta:
        model = Book
        fields = ["title", "named"]  # ok

class HiddenFilter(BaseFilter):
    named = 3

    class Meta:
        model = Book
        # error: [invalid-field-lookup] "Model `Book` has no field `named` (in `fields`)"
        fields = ["title", "named"]

class AttributeFilter(django_filters.FilterSet):
    def helper(self) -> int:
        return 1

    class Meta:
        model = Book
        # error: [invalid-field-lookup] "Model `Book` has no field `qs` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Book` has no field `form` (in `fields`)"
        # error: [invalid-field-lookup] "Model `Book` has no field `helper` (in `fields`)"
        fields = ["qs", "form", "helper"]
```

`FilterSetOptions` reads `model` off the `Meta` with `getattr`, so a `Meta` deriving from another
filterset's names that filterset's model unless it names its own:

`inherited_meta.py`:

```py
import django_filters

from mdtest_snippet import Book

class TitleFilter(django_filters.FilterSet):
    class Meta:
        model = Book
        fields = ["title"]

class AuthorFilter(TitleFilter):
    class Meta(TitleFilter.Meta):
        fields = ["title", "author__name"]  # ok

class TypoFilter(TitleFilter):
    class Meta(TitleFilter.Meta):
        # error: [invalid-field-lookup] "Model `Book` has no field `titel` (in `fields`)"
        fields = ["titel"]
```

The dict form maps each field to the lookups it is filtered by, and `get_field_parts` reads no
lookup in the field's own path:

`lookups.py`:

```py
import django_filters

from mdtest_snippet import Book

class LookupFilter(django_filters.FilterSet):
    class Meta:
        model = Book
        fields = {"title": ["exact", "icontains"]}  # ok

class PathFilter(django_filters.FilterSet):
    class Meta:
        model = Book
        # error: [invalid-field-lookup] "Model `Book` has no field `icontains` (in `fields`)"
        fields = ["title__icontains"]
```

`get_fields` drops what `Meta.exclude` names from the model's fields, so a name naming no field
drops nothing:

`exclude.py`:

```py
import django_filters

from mdtest_snippet import Book

class ExcludeFilter(django_filters.FilterSet):
    class Meta:
        model = Book
        exclude = ["titel"]  # ok
```

## A `CRUDView`'s field names

neapolitan makes a `CRUDView`'s form from `fields` with `modelform_factory()`, its filterset from
`filterset_fields` with `filterset_factory()`, and finds its object by filtering on `lookup_field`,
which its context then reads off the object. Each reads the model the view's `model` names, set on
the view or a view it derives from:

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
from neapolitan.views import CRUDView

class Bookmark(models.Model):
    url = models.URLField(unique=True)
    title = models.CharField(max_length=255)
    favourite = models.BooleanField(default=False)

class BookmarkView(CRUDView):
    model = Bookmark
    fields = ["url", "title"]  # ok
    filterset_fields = ["favourite"]  # ok
    lookup_field = "url"  # ok

class Typos(CRUDView):
    model = Bookmark
    # error: [invalid-field-lookup] "Model `Bookmark` has no field `titel` (in `fields`)"
    fields = ["url", "titel"]
    # error: [invalid-field-lookup] "Model `Bookmark` has no field `favorite` (in `filterset_fields`)"
    filterset_fields = ["favorite"]
    # error: [invalid-field-lookup] "Model `Bookmark` has no field `nme` (in `lookup_field`)"
    lookup_field = "nme"

class Inherited(BookmarkView):
    # error: [invalid-field-lookup] "Model `Bookmark` has no field `pk` (in `fields`)"
    fields = ["pk"]
    # error: [invalid-field-lookup] "`title__iexact` is a lookup on model `Bookmark`, but not an attribute of its instances (in `lookup_field`)"
    lookup_field = "title__iexact"
```

A view given a `form_class` or a `filterset_class` makes neither from the names:

`own_classes.py`:

```py
import django_filters
from django import forms
from neapolitan.views import CRUDView

from mdtest_snippet import Bookmark

class BookmarkForm(forms.ModelForm[Bookmark]):
    class Meta:
        model = Bookmark
        fields = ["url"]

class BookmarkFilter(django_filters.FilterSet):
    class Meta:
        model = Bookmark
        fields = ["title"]

class OwnClasses(CRUDView):
    model = Bookmark
    form_class = BookmarkForm
    fields = ["titel"]
    filterset_class = BookmarkFilter
    filterset_fields = ["favorite"]
```
