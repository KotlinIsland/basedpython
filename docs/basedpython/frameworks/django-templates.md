# django templates

the editor and `by check` understand django templates. completions, navigation and
diagnostics use the project's own models, views, routes and template tag libraries

```django
{% block title %}{{ title|default }}{% endblock header %}
{# error: filter `default` needs an argument #}
{# error: this closes nothing: the block open here is `title` #}
```

## completions

| position (`‸`)      | what is offered                                                                                      |
| ------------------- | ---------------------------------------------------------------------------------------------------- |
| `{% ‸ %}`           | tags of django, the installed apps and the project, with the tag that closes the current block first |
| `{{ x\|‸ }}`        | filters of django, the installed apps and the project                                                |
| `{{ ‸ }}`           | the variables the view passes to the template, and the names the template binds                      |
| `{{ book.‸ }}`      | the attributes of `book`'s type. for a model, its own fields come first                              |
| `{% extends '‸' %}` | the project's template paths                                                                         |
| `{% include '‸' %}` | the project's template paths                                                                         |
| `{% url '‸' %}`     | the project's route names, with their namespaces                                                     |
| `{% static '‸' %}`  | the files in the project's static directories                                                        |
| `{% load ‸ %}`      | the tag libraries of django, the installed apps and the project that are not loaded yet              |
| `{% block ‸ %}`     | the parent template's blocks that this template does not override yet                                |
| `{% partial ‸ %}`   | the names declared with `{% partialdef %}`                                                           |

completing a tag or filter from a library that is not loaded also adds its `{% load %}`

`{% partialdef %}` and `{% partial %}` are built into django from 6.0. on older versions they
come from
[django-template-partials](https://github.com/carltongibson/django-template-partials). they
are offered there too, but you have to write the `{% load partials %}` yourself

members that django refuses to call are offered last and struck through

## navigation

| go to definition on                   | goes to                                             |
| ------------------------------------- | --------------------------------------------------- |
| `{% extends 'blog/base.html' %}`      | that template                                       |
| `{% include 'blog/card.html#item' %}` | that template, or the `{% partialdef item %}` in it |
| `{% url 'blog:detail' %}`             | the `path(…, name='detail')` that names the route   |
| `{% partial card %}`                  | the `{% partialdef card %}` that declares it        |
| `{% block content %}`                 | the block it overrides, in the parent template      |
| `{% load blog_extras %}`              | the tag library's module                            |
| a custom tag or filter                | the python function registered for it               |
| `{{ book }}`                          | where the view passes it, or the tag that binds it  |
| `{{ book.title }}`                    | the class that `title` belongs to                   |

find references works on the same names, and lists:

- for a block, every related template that declares it, including children that override it
- for a route name, every `{% url %}` and `reverse()`
- for a tag or filter, every template that uses it, and the function that registers it
- anywhere else in a template, everything that renders the template

workspace symbol search finds models, admin classes, views, routes, templates, partials, tags
and filters. blocks are not included

## hover, hints and outline

- hovering shows the type of a variable, the documentation of a tag or filter and the
    `{% load %}` it needs, the block that is overridden, the file an `{% extends %}` refers to,
    or a route's pattern
- signature help shows the argument a filter takes, after the `:` in `{{ value|date:"…" }}`
- inlay hints show the element type of a `{% for %}` loop, and the file that an
    `{% include %}` or `{% extends %}` refers to
- the outline lists blocks and partials, and every block tag can be folded
- semantic highlighting tells django's tags and filters from the project's, and variables from
    attributes and keyword arguments

## diagnostics

`by check` and the editor report the same problems in the project's own templates:

| rule                                | what it reports                                                  |
| ----------------------------------- | ---------------------------------------------------------------- |
| `unclosed-template-block`           | a block tag that is never closed                                 |
| `unmatched-template-close`          | a closing tag that closes nothing                                |
| `misplaced-template-tag`            | a tag that is not allowed where it is written                    |
| `duplicate-template-block`          | a block name used twice in one template                          |
| `invalid-template-expression`       | an expression django cannot read                                 |
| `invalid-template-tag-arguments`    | arguments a tag does not take                                    |
| `invalid-template-filter-arguments` | an argument a filter does not take, or a missing one             |
| `unknown-template-tag`              | a tag that no library registers                                  |
| `unknown-template-filter`           | a filter that no library registers                               |
| `unloaded-template-library`         | a tag or filter used without its `{% load %}`                    |
| `unknown-template-library`          | a `{% load %}` of a library that does not exist                  |
| `unknown-template-block`            | a block that no parent template declares                         |
| `unresolved-template`               | a template that does not exist                                   |
| `unresolved-static-file`            | a static file that does not exist                                |
| `unresolved-route`                  | a route that does not exist                                      |
| `invalid-route-arguments`           | arguments a route does not take                                  |
| `template-member-alters-data`       | a method django refuses to call, such as `{{ book.save }}`       |
| `template-member-needs-arguments`   | a method that needs an argument, which a template cannot give it |

see [django support](django.md#templates) for what django refuses to compile

a check only runs when everything it needs could be read. if the settings module cannot be
read, for example, nothing is reported

an unknown variable is never reported, because a variable can come from places the checker
cannot see

to silence a diagnostic, write `{# ty: ignore #}` or `{# ty: ignore[rule-name] #}`, or set the
rule in the [configuration](../configuration.md). a comment that silences nothing is reported
as `unused-ignore-comment`. `--fix` and `--add-ignore` do not change templates

## names written in python

template and route names in python code have the same completions and navigation:

| position (`‸`)                        | what is offered              | goes to                  |
| ------------------------------------- | ---------------------------- | ------------------------ |
| `render(request, '‸')`                | the project's template paths | that template            |
| `TemplateResponse(request, '‸')`      | the project's template paths | that template            |
| `template_name = '‸'` in a view class | the project's template paths | that template            |
| `reverse('‸')`, `reverse_lazy('‸')`   | the project's route names    | whatever names the route |
| `redirect('‸')`                       | the project's route names    | whatever names the route |

the name has to be a string literal. a string with a `/` in `redirect()` is a url, not a route
name

### route handlers

the arguments a route passes are checked against the view:

```py
path("books/<int:pk>/", views.detail, name="detail")

def detail(request, pk: int): ...   # correct
def detail(request, id: int): ...   # invalid-route-handler: the route names `pk`
def detail(request): ...            # invalid-route-handler: `pk` has nowhere to go
def detail(request, pk: str): ...   # invalid-route-parameter-type: the converter gives an `int`
```

- arguments from the patterns a route is included under count too
- for a class-based view, the handlers the class defines itself are checked, such as `get`,
    `post` and `dispatch`
- in a `re_path()`, the names are checked but not the types

nothing is reported for:

- a view with `*args` or `**kwargs`
- a view behind a decorator that hides its signature
- a view that cannot be resolved
- a route that passes extra arguments through the third argument of `path()`
- a project whose routes cannot all be read

## types of template variables

a variable has the type of the value the view passes:

```by
# blog/views.py
def post(request):
    book = Book.objects.get(pk=1)
    return render(request, "blog/post.html", {"book": book})
```

```django
{# blog/templates/blog/post.html #}
{{ book.author.name }}
```

the context is read from:

- the dict in `render(request, "…", {…})` and `TemplateResponse(request, "…", {…})`
- a class-based view with a `template_name`: its `context_object_name`, its `extra_context`, and
    assignments to `context["…"]` in its `get_context_data`

when several views render a template, all their variables are offered

`{% for %}` and `{% with %}` bind typed names:

```django
{% for entry in shelf %}
    {{ entry.title }}      {# `entry` is one element of `shelf` #}
{% endfor %}

{% with writer=book.author %}
    {{ writer.name }}      {# `writer` is `book.author` #}
{% endwith %}
```

a callable is called, as django does:

```django
{{ book.get_absolute_url }}                       {# `str`, not the method #}
{% for c in book.author.book_set.all %}           {# a `Book`, through the manager #}
    {{ c.title }}
{% endfor %}
```

- a method that needs an argument is not called, and is reported
- a class marked `do_not_call_in_templates`, such as django's `Choices`, is not called
- a method marked `alters_data` is reported, because django does not call it. these are `save`,
    `delete` and their async versions on a model, and `create`, `update` and the `bulk_*` methods
    on querysets and managers, including overrides of them:

```django
{{ book.save }}                {# warning: django will not call `save` from a template #}
{{ book.author.book_set.create }}
```

## which files are templates

- a file the editor opens as `django`, `django-html`, `django-txt` or `htmldjango`
- a `.html`, `.htm`, `.txt`, `.xml`, `.django` or `.dj` file below a directory named `templates`

jinja templates are not supported, and are left alone

templates, static files and tag libraries are found by django's conventional directories:

- `**/templates/**`: templates
- `**/static/**`: static files
- `**/templatetags/*.py`: tag libraries

the settings module that `manage.py` names adds to these:

| setting                               | what it adds                                                  |
| ------------------------------------- | ------------------------------------------------------------- |
| `TEMPLATES[*]["DIRS"]`                | template directories with other names                         |
| `TEMPLATES[*]["APP_DIRS"]`            | which of two templates with the same name is used             |
| `TEMPLATES[*]["OPTIONS"]["builtins"]` | libraries that need no `{% load %}`                           |
| `STATICFILES_DIRS`                    | static directories with other names                           |
| `INSTALLED_APPS`                      | the apps whose templates and tag libraries are used, in order |

django's own tags and filters are read from the installed django, so they match its version

## limitations

- a context built elsewhere and passed as a variable, as in `render(request, "…", context)`, adds
    no variables
- `{{ mapping.key }}` works at runtime, but the keys of a mapping are not offered
- route names are read from the `urlpatterns` that start at `ROOT_URLCONF`. without that setting,
    each module's routes are read on their own, without namespaces and without installed packages
- routes come from `path()`, `re_path()` and rest framework routers. a router registration adds a
    `-list` and a `-detail` route, one for each `@action`, and for `DefaultRouter` an `api-root`. a
    registration without a `basename` or a readable `queryset` adds none
- a `save` method on a class that is not a django class is not reported

## see also

- [django support](django.md): models, fields and queries
- [django template language](https://docs.djangoproject.com/en/stable/ref/templates/language/)
- [django-template-partials](https://github.com/carltongibson/django-template-partials):
    `{% partialdef %}` before django 6.0
