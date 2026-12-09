# Django calls made for what they change

django marks the methods that change the database `alters_data = True`. A call to one is made for
that change, so a statement discarding what it answers is not reported as an unused result, while a
discarded read still is.

`unused-return-value` is off in the mdtest corpus, so this file turns it back on.

```toml
[environment]
python-version = "3.13"
python-platform = "linux"

[project]
dependencies = ["django==6.0.7", "django-stubs==6.0.7"]

[rules]
unused-return-value = "warn"
```

## A discarded result of a method django marks

```py
from django import forms
from django.db import models

class Item(models.Model):
    name = models.CharField(max_length=10)
    price = models.IntegerField()

class ItemForm(forms.ModelForm[Item]):
    class Meta:
        model = Item
        fields = ["name"]

def change(form: ItemForm) -> None:
    Item.objects.create(name="x", price=1)  # ok
    Item.objects.get_or_create(name="x")  # ok
    Item.objects.filter(name="x").update(price=2)  # ok
    Item.objects.filter(name="x").delete()  # ok
    Item.objects.bulk_create([Item(name="y", price=3)])  # ok
    Item(name="z", price=4).delete()  # ok
    form.save()  # ok

async def change_async() -> None:
    await Item.objects.acreate(name="x", price=1)  # ok
    await Item.objects.filter(name="x").adelete()  # ok

def read() -> None:
    Item.objects.filter(name="x")  # error: [unused-return-value]
    Item.objects.count()  # error: [unused-return-value]
    Item.objects.filter(name="x").exists()  # error: [unused-return-value]
```

## A method of the project's own

The mark is django's, so it covers only the methods django declares: a method of the project's own
that django has no equivalent of is not marked, on a model or anywhere else.

```py
from django.db import models

class Ticket(models.Model):
    def create_copy(self) -> "Ticket":
        return Ticket()

class Basket:
    def create(self) -> int:
        return 1

def make(ticket: Ticket) -> None:
    ticket.create_copy()  # error: [unused-return-value]
    Basket().create()  # error: [unused-return-value]
```
