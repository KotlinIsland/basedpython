# django support

the type checker reads django models the way django does. it knows the types of fields,
constructors, reverse accessors and querysets, and it checks field names in lookups:

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    birthday = models.DateField(null=True)

class Book(models.Model):
    title = models.CharField(max_length=200)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)

def example(author: Author, book: Book):
    author.name      # str
    author.birthday  # date | None
    book.author      # Author
    author.book_set  # the related manager of `Book`

    Book.objects.filter(author__name="Ada")
    Book.objects.filter(author__nme="Ada")  # error: `Author` has no field `nme`
```

[django templates](django-templates.md) are supported too

## setup

install `django-stubs`, because django has no type annotations of its own:

```sh
uv add --dev django-stubs
uv add --dev djangorestframework-stubs   # with django rest framework
```

`missing-framework-stubs` warns when django is installed without them. most types are then
`Unknown`, but relations and their names are still read

many checks need the project's settings. the settings module is the one that `manage.py`,
`wsgi.py` or `asgi.py` assigns to `DJANGO_SETTINGS_MODULE`. a project that uses
`settings.configure()`, or sets the module only in its environment, does not get those checks

## models

### fields

- `author.name` has the type of the field's value, and `Author.name` is the field itself
- `null=True` adds `None` to the type
- a relation to a model named by a string is resolved as django resolves it: `"self"`,
    `"Author"` in the same app, or `"library.Author"`. `through` works the same way. apart from
    `"self"`, this needs the settings module
- a field that an abstract model declares belongs to each model that inherits it. binding the
    name in the inheriting model removes the field, as in `username = None`

hovering a field shows its column, `null`, default, `choices` and `help_text`, and the type an
instance has for it

### primary keys

- `id` is added when the model declares no key, and `pk` is an alias of the key
- a foreign key `author` also gives `author_id`, with the type of the key it refers to
- a key can be assigned any value its field accepts, so `Author(id="3")` is valid

### constructors

```by
Author(name="Ada", birthday=None)
Author(nme="Ada")   # error: unknown-argument
Book(author_id=1)
```

every parameter is a keyword and is optional, because django checks required values when it
saves. the constructor also takes `id`, `pk`, `author_id` and any property with a setter

### reverse accessors

`author.book_set` exists on `Author` wherever `Book` is declared. `related_name`,
`related_query_name` and `Meta.default_related_name` are followed, including the
`%(app_label)s` and `%(class)s` placeholders

- a relation to `"self"` gives the model an accessor to itself. a symmetrical
    `ManyToManyField("self")` has none
- a field class of your own is followed when its `__init__` passes its arguments on to django's
    with a plain `super().__init__(...)` call

in an editor, going to the definition of `book.author_id`, `author.book_set` or
`author.get_name_display()` opens the field that creates it

### multi-table inheritance

a model that inherits from a concrete model `Place` has the link field `place_ptr` and its
`place_ptr_id`. they are attributes, constructor keywords and lookup fields. a
`OneToOneField(parent_link=True)` replaces the link

### model definition checks

`invalid-model-definition` reports what django refuses when it creates a model or runs its
system checks:

- `on_delete=SET_NULL` without `null=True`, and `on_delete=SET_DEFAULT` without a default
- a relation to an abstract model, or to a model of an app that is not installed
- a relation whose reverse name clashes with a field or with another relation's reverse name
- an unknown option in `Meta`

these rules report related mistakes:

| rule                           | what it reports                                                                |
| ------------------------------ | ------------------------------------------------------------------------------ |
| `abstract-class-instantiation` | calling an abstract model                                                      |
| `shared-field-default`         | a mutable default such as `JSONField(default=[])`, which every instance shares |
| `invalid-signal-receiver`      | a signal receiver without `**kwargs`                                           |

## queries

`invalid-field-lookup` reports a name that is not a field, or a value the field does not accept.
relations are followed in both directions, so `Author.objects.filter(book__title="x")` is checked
against `Book`

| call                                                        | what is checked                                                                     |
| ----------------------------------------------------------- | ----------------------------------------------------------------------------------- |
| `filter()`, `exclude()`, `get()`                            | field names and values, also inside a `Q(...)`                                      |
| `create()`, `update()`                                      | field names and values. `update()` refuses `pk`, many-to-many and reverse relations |
| `get_or_create()`, `update_or_create()`                     | the keys of `defaults` and `create_defaults`                                        |
| `order_by()`, `only()`, `defer()`, `values()`, `distinct()` | field names                                                                         |
| `bulk_create()`, `bulk_update()`, `in_bulk()`               | the field names passed as strings                                                   |
| `save(update_fields=...)`, `refresh_from_db(fields=...)`    | the field names passed as strings                                                   |
| `dates()`, `datetimes()`                                    | that the field is a date or datetime field                                          |
| `select_related()`                                          | that each step is a foreign key or one-to-one field                                 |
| `prefetch_related()`                                        | on a manager, a name that is a single attribute                                     |
| `F("...")`, `Sum("...")` and other aggregates               | the field path                                                                      |
| `Lower("...")` and other database functions, `Window(...)`  | the field path                                                                      |
| `OuterRef("...")`                                           | the field path, in the query outside the subquery                                   |

`pk` and `author_id` work in lookups as they do in django. an `in` or `range` lookup needs an
iterable, so `filter(pages__in=5)` is an error

these rules report other calls that django raises an error for:

| rule                      | what it reports                                                                                 |
| ------------------------- | ----------------------------------------------------------------------------------------------- |
| `negative-queryset-index` | `books[-1]` and `books[:-1]`                                                                    |
| `sliced-queryset-change`  | changing a queryset after slicing it, as in `books[:5].filter(title="x")`                       |
| `unnamed-aggregate`       | a positional aggregate django cannot name, such as `annotate(Count("*"))`, or a name used twice |

these are not checked:

- the values of text lookups such as `__startswith`, because django converts them to strings
- the name of a lookup on a json, array or hstore field, or on a field whose class overrides `get_lookup`
- a `Q` that is passed as a variable
- a queryset method that your own class overrides
- names that are not written out, as in `annotate(**names)`

discarding the result of a method that changes the database, such as `create()` or `delete()`, is
not an [unused return value](../features/unused-return-value.md). discarding that of `filter()` or
`count()` is

in an editor, completion offers the names the check accepts. `Book.objects.filter(ti‸)` offers
`title=`, and after `author__` it offers the names of `Author`. this works in the keywords of a
`Q(...)`, `create()` and `update()` too, and in field names written as strings, without the `=`. the
names include `pk`, `id`, `author_id`, reverse relations and the names an earlier `annotate()` added.
in `prefetch_related()` a reverse relation is offered by its attribute name, such as `book_set`.
after a field and `__` it offers the lookups and transforms of that field, such as `year` for
`published__`

### names added by a query

names that `annotate()`, `alias()`, `values()` and `extra(select=...)` add can be used later in the
chain, and rows have an attribute for each annotation:

```by
posts = Post.objects.annotate(n=Count("tags"))
posts.order_by("n")
posts.get().n                       # int
Post.objects.annotate(title=...)    # error: conflicts with a field of `Post`
```

the attribute's type is known for `Count()`, `Sum()`, `Max()`, `Min()`, `Avg()`, `Value()` and
`F()` of a field of the model. for other expressions it is `Unknown`. a
`Prefetch(..., to_attr="name")` adds an attribute too

the names belong to the type the call returns, so they are lost in these cases:

- the queryset is annotated as `QuerySet[Post]`, `QuerySet[WithAnnotations[Post]]` or `Self`. leave
    the return type out to keep the names
- the queryset is sliced, or its class is `@final`
- a variable holds an annotated queryset on one path and a plain one on another
- the rows are read through a function such as `list()` or `sorted()`. iterating or indexing the
    queryset keeps them

read a lost name with `getattr(post, "n")`, or select it with `values("n")`

a row of `values()` is a `dict[str, Any]` once it has an added name. a row of `values_list()` is then
`Any`. a row of `values_list("title", named=True)` is a named tuple with the field's type

### managers

- `ItemQuerySet.as_manager()` and `models.Manager.from_queryset(ItemQuerySet)` have the queryset's
    public methods, and their querysets are `ItemQuerySet`
- a manager has the type of the model it is read through, including a manager inherited from
    another model
- a queryset or manager class that does not name its model, such as
    `class ShelfQuerySet(models.QuerySet)`, takes the model it is used with. lookups inside the
    class itself are not checked
- naming such a class in an annotation needs the model: `BoxQuerySet[Box]`. without it,
    `missing-type-argument` is reported
- with django-stubs 6.1 or later, `Post.objects` is an error on an abstract model, and on a model that
    only declares managers with other names

in a generic function, lookups are checked against the bound or the constraints of the type
variable

### lookups written as expressions

`filter`, `exclude`, `get` and `aget` accept lookups as expressions:

```by
Book.objects.filter(author.name == "Ursula", published > date(1970, 1, 1))
```

transpiles to:

```python
Book.objects.filter(author__name="Ursula", published__gt=date(1970, 1, 1))
```

| expression | keyword    |
| ---------- | ---------- |
| `a == v`   | `a=v`      |
| `a > v`    | `a__gt=v`  |
| `a >= v`   | `a__gte=v` |
| `a < v`    | `a__lt=v`  |
| `a <= v`   | `a__lte=v` |
| `a in v`   | `a__in=v`  |

field names and values are checked as in the keyword form, and go to definition works on them.
django's transforms can be used as attributes, as in `published.year == 2024`

a subscript reads into a `JSONField`:

```by
Doc.objects.filter(data["key"] == 1, data["a"]["b"] > 2, data[0] == 3)
```

transpiles to:

```python
Doc.objects.filter(data__key=1, data__a__b__gt=2, data__0=3)
```

a name that is already defined, as a variable, a parameter, a global or a builtin, keeps its
meaning. the comparison is then an ordinary argument:

```by
def search(title: str):
    Book.objects.filter(title == title)   # compares the parameter to itself
    Book.objects.filter(id == 1)          # `id` is the builtin. write `pk == 1`
```

these expressions are not lookups. they are left as written, so an undefined name in them is
reported as `unresolved-reference`:

- `!=`. use `exclude(a == 1)` or `~Q(a=1)`
- a chained comparison (`1 < a < 5`), a reversed one (`"x" == title`), or a call on the left
- a lookup before a positional argument, or two lookups for the same keyword
- any lookup in `get_or_create()` or `update_or_create()`
- a subscript on a field that is not a `JSONField`, including `ArrayField` and `HStoreField`
- a json key that is a variable, a slice, a negative index, a number in a string (`data["0"]`), not a
    valid identifier part (`data["a b"]`), or that contains `__`
- a json key with the name of a django lookup, such as `gt`, `in` or `has_key`
- an attribute after a subscript (`data["a"].b`)

## field names in class bodies

field names written as strings in these places are checked with `invalid-field-lookup`:

- a model's `Meta.ordering`, `Meta.indexes`, `Meta.unique_together` and `Meta.constraints`,
    including the expressions and conditions in an index or a constraint
- a `ModelForm`'s `Meta.fields` and `Meta.exclude`, and the `fields` of an edit view. a field that is
    not editable is reported, as django refuses it
- a `ModelSerializer`'s `Meta.fields` and `Meta.exclude`. methods and properties of the model are
    allowed
- `ordering_fields`, `search_fields` and `filterset_fields` of a rest framework view
- these attributes of a registered `ModelAdmin`: `list_display`, `list_display_links`, `list_filter`,
    `search_fields`, `readonly_fields`, `list_editable`, `list_select_related`, `ordering`,
    `date_hierarchy`, `raw_id_fields`, `autocomplete_fields`, `filter_horizontal`, `filter_vertical`,
    `radio_fields`, `prepopulated_fields`, `fields` and `fieldsets`

each check needs a known model. these are not checked:

- a serializer or form without a `Meta.model`
- a view that builds its queryset in `get_queryset()`
- in a model, form, serializer or view, a list with an element that is not a string literal
- an admin class that its own module does not register
- the `source=` of a serializer field, because it can name an attribute the model does not have

## views, forms and admins

the model of a generic view, a form or an admin comes from the class body, so django's classes do not
need a type argument:

```by
class PostDetail(DetailView):
    model = Post

    def title(self) -> str:
        return self.object.title   # `self.object` is a `Post`
```

| class                                                              | the model comes from                            |
| ------------------------------------------------------------------ | ----------------------------------------------- |
| `DetailView`, `ListView`, `CreateView`, `UpdateView`, `DeleteView` | `queryset` or `model`                           |
| `ModelForm`                                                        | `Meta.model`                                    |
| `ModelAdmin`                                                       | `@admin.register(Post)` or `site.register(...)` |
| a rest framework view                                              | `queryset` and `serializer_class`               |
| `ModelSerializer`                                                  | `Meta.model`                                    |

for rest framework classes, the methods return the right types:

```by
class BookViewSet(viewsets.ModelViewSet):
    queryset = Book.objects.all()
    serializer_class = BookSerializer

view.get_queryset()     # QuerySet[Book, Book]
view.get_serializer()   # BookSerializer
serializer.save()       # Book
```

`missing-type-argument` is still reported for a rest framework class without a type argument

an explicit type argument is kept. the class keeps the type its stubs declare when the model is not
certain, for example when:

- the class overrides `get_queryset()`, `get_form_class()` or `get_serializer_class()`
- `queryset` and `model` name different models
- an admin class is registered in a module django does not import, or under a condition
- an admin class is passed to other code, which could register it for any model

## settings

`django.conf.settings` has the types of the values in your settings module, including values from
`from .base import *`:

```by
from django.conf import settings

settings.ROOT_URLCONF   # str
settings.DEBUG          # bool
```

these settings are `Any`:

- a container such as `DATABASES`, because other code may read keys the literal does not have
- a setting your module does not assign, even when django has a default for it

hovering a setting shows django's default, and whether your settings module sets it

`invalid-setting-value` reports a value django refuses:

```py
ALLOWED_HOSTS = "*"  # error: must be a list or a tuple
MIDDLEWARE = ["django.middleware.common.CorsMiddleware"]  # error: can't be imported
```

- a setting that must be a list or a tuple, such as `ALLOWED_HOSTS` or `INSTALLED_APPS`, and is not
- a `STATIC_URL` or `MEDIA_URL` without a slash at the end, unless `SILENCED_SYSTEM_CHECKS` names
    `urls.E006`
- an `AUTH_USER_MODEL` that is not of the form `app_label.ModelName`
- a dotted path that cannot be imported, in `MIDDLEWARE`, `INSTALLED_APPS`, `WSGI_APPLICATION`,
    `ROOT_URLCONF`, the `BACKEND` of `TEMPLATES`, `CACHES` and `STORAGES`, and other settings that name
    code. `LOGGING` and `DATABASES` are not checked

go to definition and completion work in these dotted paths. a value that is read from the
environment, changed with `+=` or assigned under a condition is not checked

### the user model

the user model is the one that `AUTH_USER_MODEL` names, or django's `User`:

```by
from django.contrib.auth import get_user_model
from django.http import HttpRequest

get_user_model()        # type[Customer], for AUTH_USER_MODEL = "accounts.Customer"

def view(request: HttpRequest):
    request.user        # Customer | AnonymousUser
    if request.user.is_authenticated:
        request.user    # Customer
```

`ForeignKey(settings.AUTH_USER_MODEL, ...)` refers to it too. when the model cannot be found, the
type is `AbstractBaseUser`

## template and route names

a template or route name that django would not find is reported where python code uses it:

```by
def post(request):
    return render(request, "blog/psot.html")  # error: unresolved-template

def moved(request):
    return redirect("blog:show")  # error: unresolved-route
```

- `unresolved-template` checks `render`, `render_to_string`, `get_template`, `select_template`,
    `TemplateResponse`, `SimpleTemplateResponse` and a view's `template_name`
- `unresolved-route` checks:
    - `reverse`, `reverse_lazy`, `redirect` and `resolve_url`. for the last two, a string with a `/` or
        a `.` is a url
    - a redirect view's `pattern_name`
    - the `login_url` of the auth decorators and mixins
    - the `LOGIN_URL`, `LOGIN_REDIRECT_URL` and `LOGOUT_REDIRECT_URL` settings
- `invalid-route-arguments` checks the number and names of the arguments a route is reversed with. it
    does not check their values

the arguments a route passes to its view are checked too: see
[route handlers](django-templates.md#route-handlers)

a missing name is only reported when every place django would search can be read

templates are not checked when:

- the settings use a template engine other than django's, or set `loaders`
- a path in `DIRS` is not absolute, or is computed in a way the checker cannot follow.
    `BASE_DIR / "templates"` and `f"{BASE_DIR}/templates"` are fine
- an installed app cannot be found
- the project overrides `TEMPLATES` or `INSTALLED_APPS`, as a test can
- a view defines `get_template_names()`, or is a list view

routes are not checked when:

- a `urlpatterns` list is not written out, for example because a function or a router builds it. if it
    is included under a namespace, such as the admin's, only that namespace is affected
- another module changes a `urlpatterns` list
- a middleware sets `request.urlconf`, or a middleware cannot be read

## templates

`by check` and the editor check django template files (see [django templates](django-templates.md)).
they report what django raises `TemplateSyntaxError` for:

```django
{% block title %}{{ title|default }}{% endblock header %}
{# error: filter `default` needs an argument #}
{# error: this closes nothing: the block open here is `title` #}
```

- a block that is not closed, a closing tag that closes nothing, and an `{% endblock %}` that names
    another block
- a block name used twice, and an `{% extends %}` that is repeated, nested or not the first tag
- an `{% else %}`, `{% elif %}` or `{% empty %}` in a tag that does not take it
- an empty `{{ }}` or `{% %}`, an unclosed string, a name that starts with an underscore, and other
    expressions django cannot read
- a missing or unexpected filter argument
- wrong arguments to a built-in tag, or to a tag of the `i18n`, `static`, `l10n`, `tz` and `cache`
    libraries
- wrong arguments to a tag that is registered with `simple_tag`, `inclusion_tag` or
    `simple_block_tag`
- a tag or filter that is not registered or not loaded, and a `{% load %}` of an unknown library

a tag or filter library may use decorators or calls such as `register.filter("shout", shout)`. when
a template uses a tag with a parser of its own, or a library that cannot be read, the part after it
may not be checked

## running tests

`by run manage.py test` runs `.by` and `.py` tests (see [`by run`](../by-run.md#tests)). an
editor uses it too, or pytest when a plugin such as pytest-django sets django up (see
[which runner is used](../features/editor.md#which-runner-is-used))

## running management commands

an editor shows code lenses that run `manage.py`:

- `test` on a test case and its methods
- `migrate` and `sqlmigrate` on a migration
- `makemigrations` on an app's models module

the command runs in the background in the directory of `manage.py`, as
`by run manage.py test blog.tests.BookTest`. files it writes, such as a new migration, are created
in the project. it uses the python environment selected in the editor, or else the one
[`by run`](../by-run.md) finds

when the command ends, the editor shows whether it succeeded and the last line it wrote. the full
output is in the language server's log. a command cannot ask for input: when `makemigrations` asks
whether a field was renamed, it gets no answer

commands that need a terminal, such as `runserver` and `shell`, are refused, with the command line
to run instead. nothing runs in a workspace the editor does not trust

## limitations

### unknown apps

a model attribute or lookup that does not exist is only reported when every installed app can be
read. without a settings module, or with an `INSTALLED_APPS` value that cannot be read, an unknown app
could add a relation to any model

### custom field types

a field class without type information gives `Unknown`. declare the types it reads and accepts with
the type parameters of `models.Field`

### models created dynamically

models created with `type()` or by a factory function are not checked

### conditions in a model's `Meta`

a `Meta` option or field argument that is computed from another model, as in
`abstract = Club.member_set is not None`, may not be evaluated. the model is then checked as if it
could be either abstract or concrete, and fewer names are reported

### rest framework

- `BookSerializer(data=[...], many=True).save()` returns a list at runtime, but is typed as one model.
    `self.get_serializer(data=..., many=True)` in a view is not affected
- the keys and values of `.data` and `.validated_data` are untyped, because a serializer can add, remove
    and rename them

## errors

the `init(...)` shorthand and `data class` are errors on a model, because django creates the
constructor. `by run`, `by build` and `by transpile` report them, and `by check` does not:

```by
class Author(models.Model):
    init(let name: str)  # error
```

declare fields instead, or write a plain `def __init__`

## see also

- [django templates](django-templates.md): template files
- [django documentation](https://docs.djangoproject.com/)
- [django-stubs](https://github.com/typeddjango/django-stubs)
- [using basedpython features with frameworks](index.md#basedpython-features-and-framework-compatibility)
