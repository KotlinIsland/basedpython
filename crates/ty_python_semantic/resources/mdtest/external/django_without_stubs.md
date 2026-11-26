# Django without stubs

Without `django-stubs`, ty reads django's own source, which warns that the types are incomplete.

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django==6.0.7"]
```

## Reverse accessors

django's field classes take no type parameters in its source, and a constructor hands the keywords
it doesn't name on to the constructor it extends through `**kwargs`: `OneToOneField` takes
`related_name` and `parent_link` to `ForeignKey`'s. ty follows them there, so a reverse accessor is
named as django names it. A manager accessor holds an instance of a class django builds as it adds
the accessor, which only the stubs describe, so it is `Unknown` here.

The signature ty infers for each constructor from its body asks `to` for `_meta`, which the body
reads inside a `try` that catches the `AttributeError`, so a relation field whose `to` is a string
is reported. A model has the `_meta` `ModelBase` sets on it.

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
# error: [missing-framework-stubs]
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)

class Book(models.Model):
    author = models.ForeignKey(Author, on_delete=models.CASCADE, related_name="books")
    editor = models.ForeignKey(Author, on_delete=models.CASCADE)

class Profile(models.Model):
    author = models.OneToOneField(Author, on_delete=models.CASCADE, related_name="bio")

class Avatar(models.Model):
    author = models.OneToOneField(Author, on_delete=models.CASCADE)

class Tag(models.Model):
    authors = models.ManyToManyField(Author, related_name="tags")

author = Author()
reveal_type(author.books)  # revealed: Unknown
reveal_type(author.book_set)  # revealed: Unknown
reveal_type(author.bio)  # revealed: Profile
reveal_type(author.avatar)  # revealed: Avatar
reveal_type(author.tags)  # revealed: Unknown

# error: [missing-attribute]
author.profile

# error: [missing-attribute]
author.tag_set

# `ModelBase` gives each model it registers its exceptions and, without a manager of its own, an
# `objects` manager. Each to-one relation has its column:
reveal_type(Author.DoesNotExist)  # revealed: type[ObjectDoesNotExist]
reveal_type(Author._meta)  # revealed: Options
reveal_type(Author.objects)  # revealed: Unknown
reveal_type(Book().author_id)  # revealed: Unknown

# A relation to the model itself reads its keywords the same way, and a symmetrical many-to-many
# relation has no reverse side.
class Person(models.Model):
    # TODO: no error
    # error: [invalid-argument-type]
    friends = models.ManyToManyField("self")
    # TODO: no error
    # error: [invalid-argument-type]
    followers = models.ManyToManyField("self", symmetrical=False, related_name="following")
    twin = models.OneToOneField("self", null=True, on_delete=models.CASCADE, related_name="mirror")

person = Person()
reveal_type(person.following)  # revealed: Unknown
reveal_type(person.mirror)  # revealed: Person

# error: [missing-attribute]
person.person_set

# A child that declares its link to its parent with `parent_link=True` gets no link of django's.
class Place(models.Model):
    name = models.CharField(max_length=100)

class Cafe(Place):
    place = models.OneToOneField(Place, on_delete=models.CASCADE, parent_link=True, related_name="cafe")

reveal_type(Place().cafe)  # revealed: Cafe

# error: [missing-attribute]
Cafe().place_ptr
```
