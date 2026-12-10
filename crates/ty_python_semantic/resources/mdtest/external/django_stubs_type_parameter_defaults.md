# Django stubs that type a field by its constructor

From 6.1.3, `django-stubs` declares the types a field class sets and gets as defaults of its type
parameters, and gives what `null=True` and a `to=` model make by constructor overloads whose `self`
is annotated with the field they make. A field then reads as the stubs' own constructor makes it.
Stubs that leave the field's types to their mypy plugin are covered in
`django_stubs_plugin_types.md`.

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django==6.0.7", "django-stubs==6.1.3"]
```

## Field types

A field reads as the type its class's type parameter defaults give:

```py
from datetime import datetime, timedelta
from django.db import models

class Track(models.Model):
    title = models.CharField(max_length=100)
    plays = models.IntegerField()
    liked = models.BooleanField(default=False)
    added = models.DateTimeField()
    length = models.DurationField()
    artwork = models.BinaryField()
    path = models.FilePathField()

track = Track.objects.get(pk=1)
reveal_type(track.title)  # revealed: str
reveal_type(track.plays)  # revealed: int
reveal_type(track.liked)  # revealed: bool
reveal_type(track.added)  # revealed: datetime
reveal_type(track.length)  # revealed: timedelta
reveal_type(track.artwork)  # revealed: bytes | memoryview[int]
reveal_type(track.path)  # revealed: str
reveal_type(track.pk)  # revealed: int

reveal_type(models.CharField())  # revealed: CharField[str | int, str]
```

A field is written and filtered on with what its `__set__` takes, which includes an expression:

```py
from django.db.models import F

Track.objects.filter(plays__gt=F("plays") * 2)  # ok
Track.objects.update(plays=F("plays") + 1)  # ok
track.plays = F("plays") + 1  # ok

# error: [invalid-field-lookup]
Track.objects.filter(added=1)
```

## `null=True`

A literal `null=True` picks the overload whose `self` makes the field nullable. A `null=` that isn't
a literal reaches the overload the stubs deprecate, which can't say whether `None` is held, so the
field is left gradual, and the stubs' deprecation is reported:

```py
from django.db import models

def nullable() -> bool:
    return True

class Track(models.Model):
    title = models.CharField(max_length=100, null=True)
    plays = models.IntegerField(null=False)
    # error: [deprecated]
    note = models.TextField(null=nullable())

track = Track.objects.get(pk=1)
reveal_type(track.title)  # revealed: str | None
reveal_type(track.plays)  # revealed: int
reveal_type(track.note)  # revealed: Unknown
```

## Foreign keys and many-to-many fields

A model class given as `to=` is the related model the stubs' overloads make the field hold, and a
model named by a string is the one django's app registry resolves it to, which the stubs can't
resolve:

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

class Artist(models.Model):
    name = models.CharField(max_length=100)

class Track(models.Model):
    artist = models.ForeignKey(Artist, on_delete=models.CASCADE)
    producer = models.ForeignKey(Artist, on_delete=models.CASCADE, null=True, related_name="+")
    album = models.ForeignKey("Album", on_delete=models.CASCADE)
    featuring = models.ManyToManyField(Artist, related_name="features")

class Album(models.Model):
    title = models.CharField(max_length=100)

track = Track.objects.get(pk=1)
reveal_type(track.artist)  # revealed: Artist
reveal_type(track.artist_id)  # revealed: int
reveal_type(track.producer)  # revealed: Artist | None
reveal_type(track.producer_id)  # revealed: int | None
reveal_type(track.album)  # revealed: Album
reveal_type(track.featuring)  # revealed: ManyRelatedManager[Artist, Unknown]
reveal_type(track.featuring.all())  # revealed: QuerySet[Artist, Artist]

artist = Artist.objects.get(pk=1)
reveal_type(artist.track_set)  # revealed: RelatedManager[Track, QuerySet[Track, Track]]
reveal_type(artist.features)  # revealed: ManyRelatedManager[Track, Unknown]

# error: [invalid-assignment]
track.artist = Album.objects.get(pk=1)
```

## Managers

From 6.1.3 a manager's class is generic over its queryset too, defaulting to `QuerySet` of its
model. A manager a model's body binds is read through the model as a manager of that model, its
queryset type included, as django's `ManagerDescriptor` gives it:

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

class TrackQuerySet(models.QuerySet["Track"]):
    def liked(self) -> "TrackQuerySet":
        return self.filter(liked=True)

class Track(models.Model):
    title = models.CharField(max_length=100)
    liked = models.BooleanField(default=False)

    entries = models.Manager()
    via = models.Manager.from_queryset(TrackQuerySet)()
    pub = TrackQuerySet.as_manager()

reveal_type(Track.entries)  # revealed: Manager[Track, QuerySet[Track, Track]]
reveal_type(Track.entries.all())  # revealed: QuerySet[Track, Track]
reveal_type(Track.via)  # revealed: ManagerFromTrackQuerySet[Track, QuerySet[Track, Track]]
reveal_type(Track.via.filter(title="t").liked())  # revealed: TrackQuerySet
reveal_type(Track.pub)  # revealed: ManagerFromTrackQuerySet[Track, TrackQuerySet]

Track.entries.filter(title="t")  # ok
# error: [invalid-field-lookup]
Track.entries.filter(titel="t")
# error: [invalid-field-lookup]
Track.via.filter(titel="t")
```

## The `objects` manager

These stubs type the `objects` manager django gives a model with no manager of its own through a
`__getattr__` on `ModelBase`, which django's `ModelBase` doesn't have. A model reads `objects` where
django gives it to the model or a model it inherits from, and any other name it lacks is missing:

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

class Restaurant(Place):
    seats = models.IntegerField()

class Track(models.Model):
    title = models.CharField(max_length=100)

    tracks = models.Manager()

class Stamped(models.Model):
    class Meta:
        abstract = True

reveal_type(Place.objects)  # revealed: Manager[Place, QuerySet[Place, Place]]
reveal_type(Restaurant.objects)  # revealed: Manager[Restaurant, QuerySet[Restaurant, Restaurant]]

# error: [missing-attribute] "Class `Track` has no attribute `objects`"
Track.objects
# error: [missing-attribute] "Class `Stamped` has no attribute `objects`"
Stamped.objects
# error: [missing-attribute] "Class `Place` has no attribute `Meta`"
Place.Meta
# error: [missing-attribute] "Class `Place` has no attribute `title`"
Place.title
```

## A user model removing a field

These stubs declare the fields of `AbstractUser` and `AbstractBaseUser` with no value, where django
binds each to a field and declares nothing. django copies a field of an abstract model to a model
only where the model binds no value of its name, so a user model may remove one with `None`. A name
the stubs declare that django binds no field to is still checked against its declaration:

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
    EMAIL_FIELD = 1  # error: [invalid-assignment]

reveal_type(EmailUser.username)  # revealed: None | Unknown

# error: [invalid-field-lookup] "Model `EmailUser` has no field `username`"
EmailUser.objects.filter(username="x")
```
