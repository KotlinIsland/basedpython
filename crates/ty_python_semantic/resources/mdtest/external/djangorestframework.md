# Django REST framework

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django-stubs==6.1.3", "djangorestframework-stubs==3.18.2"]
```

## Model serializers

Like a Django model form's, a `ModelSerializer`'s nested `Meta` configures it and stays on the
class, so a `Meta` that doesn't inherit from its parent's `Meta` is an incompatible override.

```py
from django.db import models
from rest_framework import serializers

class Book(models.Model):
    title = models.CharField(max_length=200)

class BookSerializer(serializers.ModelSerializer[Book]):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ("id", "title")

    class Other: ...
```

This also applies when the parent is a user-defined serializer.

```py
class SummarySerializer(BookSerializer):
    class Meta:  # error: [incompatible-attribute-override]
        model = Book
        fields = ("title",)

    class Other: ...  # error: [incompatible-attribute-override]
```
