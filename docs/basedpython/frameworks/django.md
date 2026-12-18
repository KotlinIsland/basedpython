# django support

basedpython supports django models. the type checker understands django's unannotated field syntax and synthesizes precise constructor and member types.

## what works

### model field types

- unannotated field assignments like `name = CharField(max_length=100)` are understood: the field type is inferred from the descriptor
- a field's types are read as the installed django-stubs declare them: from 6.1.3 by the defaults of the field class's type parameters and by the constructor overloads that give what `null=True` and a `to=` model make, and in earlier stubs, which leave them to their mypy plugin, by the types each field class declares for the plugin, the `to=` model and `null=True` applied as the plugin applies them
- `null=True` correctly widens field types to include `None`
- field access on instances: `author.name` → `str`, `author.birthday` → `date | None`
- field access on the class: `Author.name` → the descriptor type
- hovering a field, where it is declared or read, shows what django makes of it as far as the call says: its column (`db_column`, or else its attname, `author_id` for a `ForeignKey`), `null`, its default, its `choices` and its `help_text`. hovering the declaration also shows what an instance reads it as (`str`, `date | None`), which no annotation on the declaration may say, as the class attribute is the field itself. an option a `**` splat may give is left out, and so is every option of a field class of the project's own, whose constructor may read them its own way
- a relation field naming its model by a string points at the model django resolves: `ForeignKey("self")` at the model whose body declares it, `ForeignKey("Author")` at a model of that model's own app, and `ForeignKey("library.author")` at one of the app labelled `library`, the name compared in lower case. a string `through` names the intermediate model the same way. the model is looked for where django has registered it by the time it resolves the string: the `models` module of the app the label names, and the module declaring the field
    - a field declared on an abstract model is resolved against each concrete model inheriting it, each in its own app, so it keeps the stubs' gradual types, as does a string naming no model the app registry holds, an abstract one, or one swapped out by its `swappable` setting. without a settings module the installed apps can't be told, so only `"self"` is resolved
    - a field of an abstract model is a field of the models django copies it to, and of no other: a model whose own body binds the name, as `title = None` or `username = None` in a custom user model, or that has a class before the abstract model in its mro holding it, doesn't get the field, so it can't be looked up, constructed with or read as one, and may be annotated. what removes it is the value bound, whatever the name is declared as, and a declaration django-stubs give a field django declares nothing for doesn't govern that value. what the model binds, another field included (`code = IntegerField()` over `code = CharField()`), overrides nothing of the abstract model's, unless the abstract model declares the name. a concrete parent's field is reached through the link to the parent, so binding its name in the child removes nothing

### model construction

- `Author(name="Alice", birthday=None)` constructor checks correctly
- all constructor parameters are optional (django enforces constraints at save time, not construction)
- foreign key fields, foreign key attnames, the automatic `id` and `pk` are all constructor keywords: `Book(author_id=1)`, `Book(author=author_instance)` and `Author(id=1)`
- a property with a setter is a constructor keyword too, taking what its setter takes, as django assigns a keyword that names no field to the property of that name: `Author(full_name="Ada Lovelace")`. a property without a setter raises when django assigns it, and a `cached_property` is no property, so both are reported
- reverse accessors: `author.book_set` resolves to `RelatedManager[Book]`
    - a relation to `"self"` or to the model's own name gives the model its own reverse accessor, so `ForeignKey("self", related_name="children")` gives `node.children`. one declared on an abstract model relates each concrete model inheriting it to itself. a symmetrical many-to-many relation to the model, which `ManyToManyField("self")` is unless `symmetrical=False`, has none
    - an `"app_label.Model"` reference names the model itself when the label is its own. the label is the model's `Meta.app_label`, or else the label of the app holding its module, which only the app registry knows, so without a `Meta.app_label` the accessor may be there
    - a field class of the project's own is read through its `__init__` as it hands its arguments on to django's: `super().__init__(*args, **kwargs)` passes everything on, a key it sets in `kwargs` replaces the caller's, one it gives with `kwargs.setdefault` keeps it, and a parameter of its own reaches django's as it is passed on, its default included. an `__init__` that hands them on any other way, more than once, or not as a statement of its body leaves the relation's name and target unread
    - a related name with `%(app_label)s` is formatted with the model's `Meta.app_label`. without one the label is the app registry's, so `related_name="%(app_label)s_comments"` gives every accessor some label spells, `blog_comments` among them, and a lookup segment it could spell is not reported
- in an editor, going to the definition or declaration of a member django adds to a model opens the field it is added for, as nothing declares the member itself: `book.author_id` opens `Book.author`, `author.book_set` opens the `author` field `Book` declares, and `kitchen.get_color_display()` opens `Kitchen.color`. the field has another name, so finding references to the member and renaming it don't take the field for its declaration
- primary keys: `id` is auto-synthesized; `pk` is an alias
    - a key, and the `<field>_id` attname of a foreign key, is read as one type and assigned as another, as a field is. `author.id` is an `int`, and assigning it, as `author.pk = "3"`, `Author(id="3")` or `create(id="3")`, takes what the key's field takes: the `AutoField` django adds, or the field the model declares. `book.author_id` is assigned what `Author`'s key is, or what the field `to_field` names is
- multi-table inheritance: a model inheriting from a concrete model has the one-to-one link django adds to it, `place_ptr` for a parent `Place`, and its `place_ptr_id` attname, as attributes, constructor keywords and lookup fields
    - a grandchild has its own link to its parent and the links its parent has, so `Pizzeria(Restaurant(Place))` has `restaurant_ptr` and `place_ptr`
    - the link is named after the parent's concrete model, so a parent that is a proxy of `Place` gives `place_ptr` too
    - a child that declares a one-to-one field to its parent with `parent_link=True` has that field as its link and no other, and a child that already has an attribute of the link's name, from its own body or from any class it inherits from, gets no link
    - an abstract model inheriting from a concrete one is linked to it too, and the models inheriting from the abstract model copy that link with its other fields
    - a model whose abstractness can't be told has its links all the same, since django links an abstract model as it does a concrete one. a model inheriting it may be linked to it, so the name of that link is not reported
- options a stub leaves unsaid: a stub that declares an option of a `Meta`, such as `abstract`, with no value says nothing of what it is, so it is read from the class the stub describes in the module's own source, and where that class's body doesn't bind it, from that class's own bases, as `getattr` finds it at runtime. django-stubs declare the `Meta.abstract` of `AbstractUser`, `AbstractBaseUser`, `PermissionsMixin` and `AbstractBaseSession` so, and django's source says each is abstract: a custom user model copies their fields and has no link to any of them
- a value django reads while a class statement runs — an option of a model's `Meta`, a base of the `Meta`, an argument of one of its fields — sees what the classes created before it added, and nothing else:
    - in its own module, it sees what django added to the models python has certainly created before the class statement it is in: those of the statements earlier in the same block, or in a block holding it. `class Meta(Base.Meta)` reads the `Meta` an earlier abstract `Base` kept, and `related_name="r2" if Club.r1 is not None else "no2"` reads the accessor an earlier relation added to `Club`. a model in a branch of an `if`, a `try`, a loop, a `with`, a `match` case or the `else` of a `let` that the value is outside of may not have been created, so what django added to it can't be told. two branches are certain: the `else` of a `try` runs only once its body has run to its end, so it sees the models the body made, and a branch of an `if` whose tests literals decide is taken whatever the program: `if True:` and `if flag or True:` take their body, `if 0:` its `else`, and a later `elif 1:` after tests that are all false is taken. a test only types decide, as `sys.version_info >= (3, 8)`, is not read here
    - it doesn't see the accessor its own model's relations add, nor those of a later model, as django hasn't added them yet. so `abstract = Club.member_set is not None`, in the model whose foreign key to `Club` adds `member_set`, can't be told abstract or concrete: its relations may be registered, so their names are not reported
    - it sees all that django added to the models of a module the current one imports, where importing that module executes nothing that imports the current one, which makes it certainly executed first. importing a module executes the import statements it runs: those of its body and of its class bodies, conditional ones included, but not those in a function body, which run when the function is called, nor those under `if TYPE_CHECKING:`, which never run. a package the current module belongs to is already being imported when the module runs, so importing it executes nothing. either module of an import cycle may be executed first, so what django added to a model of the other one can't be told
    - a model whose abstractness can't be told may or may not keep its `Meta`, so its `Meta` is not checked against the one it inherits
    - a function it calls may run at any time, so in the function's body nothing django adds to a model is known
    - everything else, the rest of the module and every function body included, is checked as the program is once every class is created

### model definition checks

what django refuses in a model's definition, as it creates the class or in the system checks `manage.py` runs, is reported as `invalid-model-definition`, on the models django registers:

- a relation field's `on_delete` against the field's own options: `on_delete=SET_NULL` on a field without `null=True` (`fields.E320`), and `on_delete=SET_DEFAULT` on one without a `default` (`fields.E321`). a field class of the project's own, which may set either itself, isn't checked, nor is a field a concrete model copies from an abstract one
- a relation field whose `to` names a model the app registry doesn't hold (`fields.E300`): an abstract model, as `ForeignKey(Stamped, ...)` or `ForeignKey("shop.Stamped", ...)`, or a model of an app that isn't installed, as `ForeignKey("nowhere.Item", ...)`, whether or not such a model exists. a string naming a model an installed app may make, which no class statement need declare, isn't reported
- a name a model's `Meta` binds that isn't one of its options, as `verbose_name = "book"` or `index_together`, which django 5.1 removed: django raises `TypeError` as it creates the model, abstract or not. the options are the `DEFAULT_NAMES` of the installed django's `django.db.models.options`, and a name beginning with `_`, one the `Meta` inherits, and one a branch may leave unbound are left alone

calling an abstract model, as `Stamped()`, is reported as `abstract-class-instantiation`: django's `Model.__init__` raises `TypeError` for it. `type[Stamped]`, which may be a concrete model, and a model whose own `__init__` or `__new__` may not reach django's aren't reported

### queries

- queryset API: `filter()`, `get()`, `exclude()`, `create()`, `all()` are typed
- a call to a method django marks `alters_data = True` is made for what it changes, so discarding its result is not an [unused return value](../features/unused-return-value.md): `Item.objects.create(...)`, `get_or_create()`, `update()`, `delete()`, `bulk_create()` and a model form's `save()` on a line of their own aren't reported, while `filter()`, `count()` and `exists()` still are. the mark covers only the methods django's own classes declare, and an override of one
- lookup kwargs are validated: `filter(name__startswith="x")` checks that `name` is a field and `startswith` is a valid lookup for strings
- relation traversal in lookups: `filter(author__birthday__lt=date(2000, 1, 1))` follows foreign keys and checks field types
- the keywords of a `Q` given to `filter()`, `exclude()` or `get()` are lookups too: `filter(Q(title="x") | ~Q(title="y"))` reports `title`, through the `Q`s a `Q` is given and the `&`, `|`, `^` and `~` that combine them. a `Q` passed by name, or one of a subclass of `Q`, is not followed
- the value of an `in` or `range` lookup: django iterates it unless it is an expression it resolves, an `F()` or a queryset among them, so `filter(pages__in=5)` and `filter(pages__range=None)` are reported, as django raises `TypeError` for them
- a negative index of a queryset, `books[-1]`, or a slice with a negative start or stop, `books[:-1]`, is reported as `negative-queryset-index`: django's `QuerySet.__getitem__` raises `ValueError` for it. a queryset class with a `__getitem__` of its own is left alone
- the source of an aggregate given as a string, `aggregate(Sum("pages"))` or `annotate(longest=Max("author__name"))`, is read as the `F()` django's `Func` makes of it, so a path that names no field is reported. `Count("*")` names none
- an aggregate given to `annotate()`, `alias()` or `aggregate()` positionally that django can't name is reported as `unnamed-aggregate`: django names one by its `default_alias`, `tags__count` for `Count("tags")`, which it gives only an aggregate of one named source expression, and raises `TypeError` for `Count("*")`, for an aggregate given a `filter` that isn't `None`, and for one of an expression whose class gives it no `name`, as the `CombinedExpression` of `Sum(F("price") + 1)` and the `Lower()` of `Max(Lower("title"))`. `annotate()` and `alias()` also raise `ValueError` for a keyword argument given the name a positional aggregate is given, as `annotate(Count("tags"), tags__count=...)`, which is reported there. an aggregate class of the project's that names itself otherwise is left alone
- reverse relations in lookups: `Author.objects.filter(book__title="x")` spans the relation `Book.author` declares, under django's query name for it — the `related_query_name`, else the related name (`related_name` or `Meta.default_related_name`), else the declaring model's name in lower case — and a typo after it is reported against `Book`
- `pk` and an attname in a lookup are the field django's query reads them as. `filter(pk=...)` takes what the model's key takes, so `filter(pk=F("author_id"))` and `filter(id="3")` are accepted and `filter(pk=some_post)` is reported. `filter(author_id=...)` is `filter(author=...)`: it takes a row of `Author` or its key, and goes on as `author_id__name` does. a key that is itself a relation, a `OneToOneField(primary_key=True)` or the link of a multi-table child, is that relation as `pk` too. `update(author_id=...)` reads its keyword the same way
- `distinct("author__name")`, a postgres feature, resolves its field names as `order_by()` does
- `update(title="x")` keywords: django reads each with `Options.get_field` and refuses a field that isn't concrete, so a name of no field, `pk`, a many-to-many field and a reverse relation are reported. a value is checked against the field as a `create()` keyword's is
- the field names a list display gives `bulk_update(objs, fields)` and `save(update_fields=...)` are read as `update()` keywords are, so a name of no field, `pk`, a many-to-many field and a reverse relation are reported. `refresh_from_db(fields=...)` refuses a `__` path, and a name of nothing the model has, field or attribute, since a prefetched relation's name is dropped before the rest go to `only()`. a model that overrides `save` or `refresh_from_db` may read the names otherwise, so its calls are left alone
- the keys of the `defaults` and `create_defaults` dicts `get_or_create()` and `update_or_create()` create a row with are read as django's `_extract_model_params` reads them, so a key that names no field and no property with a setter, a `__` path among them, is reported. `bulk_create()`'s `update_fields` and `unique_fields` are read as `bulk_update()`'s fields are, once it is given rows, `in_bulk(field_name=...)` as a name the model has, and the field `dates()` and `datetimes()` take as a lookup through relations to a date field, or for `datetimes()` a datetime field
- `select_related("author__profile")`: each segment must be a foreign key or one-to-one field of the model reached so far, as django's compiler requires, so a name of no field, a concrete field, an attname, `pk` and a many-to-many field are reported. a reverse relation is followed only when it is one-to-one, which isn't read, so a path stops being checked at one
- `prefetch_related("tags")` and `Prefetch("tags")` on a manager: a single attribute the model doesn't have is reported, as django raises `AttributeError` for it once a row is fetched. a lookup of several attributes, a lookup on a queryset, which may carry an earlier call's `to_attr`, and a name an earlier `to_attr` of the same call stores are left alone
- the names a queryset's chain adds: `Post.objects.annotate(n=Count("tags"))` is a queryset of `Post` that also has the name `n`, so `order_by("n")`, `filter(n__gt=1)` and `values("n")` resolve it, `order_by("title")` is still reported, and so is `only("n")`, since `only()`, `update()` and `create()` read the model's fields alone. `alias()` and the keywords of `values()` add names the same way. a `FilteredRelation` is a relation under another name, which a path continues through and `select_related()` follows. where a call doesn't write the names it adds, `annotate(Count("tags"))` or `annotate(**names)`, a name the model doesn't have isn't reported, and a path through one of the model's fields still is. a row of the queryset has an attribute for each name `annotate()` added, whether a method such as `get()` or `first()` gives it or the queryset is iterated or indexed: `Post.objects.annotate(n=Count("tags")).get().n` is an `int`. the attribute is what django's resolution of the expression's `output_field` gives where the code makes that certain: `Count()` is an `int`, `Sum()`, `Max()` and `Min()` read their source's field and are `None` over no rows unless given a `default`, `Avg()` of an integer field is a `float`, `Value()` follows its value, and `F()` the field it names. anything else, an `F()` of a path through relations among them, is `Unknown`. a `Prefetch` with a `to_attr` given to `prefetch_related()` gives a row that attribute too: a `list` of the related rows for a relation a manager reads, and the related row or `None` for a forward one, the rows of the `Prefetch`'s queryset where it is given one. a lookup through a relation (`post_set__tags`) sets it on the objects it ends at instead, and `prefetch_related(None)` clears it. a name `alias()` adds isn't on a row, nor is a `FilteredRelation`'s, and a row `create()` or `get_or_create()` makes has its model's attributes alone. the queryset's type shows the names: `QuerySet[Post, Post] & DjangoQueryNames[Literal["n"], Never, Never, <Protocol with members 'n'>]`
- a name `annotate()` or `alias()` gives that a field of the model already has: `Post.objects.annotate(title=...)` reports `` The annotation `title` conflicts with a field of model `Post` ``, as django raises for each name and attname `Options.get_fields()` lists, a parent's fields, the automatic `id` and the relations other models declare under their query names among them. `pk`, a property, a reverse accessor and a hidden relation are none of them, and a name an earlier call added may be given again. after `values()` or `values_list()` django refuses the names selected instead, so a queryset of such rows is left alone
- a queryset method a class of yours overrides is left alone: `class PostQuerySet(models.QuerySet[Post])` may define `order_by(self, *aliases)` and read its arguments in any way, so only a call that runs django's own method has its names checked. that holds through a manager, which calls the method of what its `get_queryset()` returns, and through a related manager, which is made from the model's default manager
- managers made from a queryset: `objects = ItemQuerySet.as_manager()` and `models.Manager.from_queryset(ItemQuerySet)()` are the class django makes. the queryset's methods that are public or marked `queryset_only = False`, and not marked `queryset_only = True`, are the manager's, and `filter()`, `all()` and every other method that reaches the queryset return the queryset class, so `Item.objects.filter(price=1).cheap()` is checked. a class that inherits from `from_queryset(...)` keeps its own methods, and so does the manager `from_queryset` is called on
- a model's own manager is not checked against the `objects` manager that django-stubs before 6.1 declare on `Model`
- a manager is of the model it is read through: `Shelf.stock`, where `stock = models.Manager()`, is `Manager[Shelf]`, and so is a manager the model inherits, from an abstract model or a registered one, read through it. this holds for a manager class generic over its model, `class ShelfManager(models.Manager[M])` included. from django-stubs 6.1.3 a manager's class is generic over its queryset too, and the queryset it defaults to is of the model as well: `Manager[Shelf, QuerySet[Shelf, Shelf]]`
- the `objects` manager django-stubs from 6.1 type by a `__getattr__` on `ModelBase`, which django's `ModelBase` doesn't have, is read only where django gives it to the model or a model it inherits from, so `Post.objects` on a model with managers of its own, or on an abstract model, is reported, and so is any other name a model lacks
- a queryset or manager class written without its model, `class ShelfQuerySet(models.QuerySet)` or `class ShelfManager(models.Manager)`, is generic over the model, as django-stubs' mypy plugin reads it, and so is the class `from_queryset()` makes. so `objects = ShelfQuerySet.as_manager()` read through `Shelf` is `ManagerFromShelfQuerySet[Shelf]`, its querysets are `ShelfQuerySet[Shelf, Shelf]`, and the lookups through them are checked. inside the queryset class, and in a class deriving from it or from the class `from_queryset()` makes without type arguments, the queryset may be of any model, so its own lookups are not checked. a class that is generic otherwise, through a type parameter of its own or through another base, is left as it is written
- a lookup through a queryset or manager whose model is a type variable is checked as an attribute of a value of the variable is: `def newest(rows: models.QuerySet[M])`, with `M` bound to `models.Model`, reports `rows.filter(created__gt=0)` against `Model`, and with `M` constrained to `Box` and `Shelf`, a lookup is reported against the first of them it fails for. `Self` is bound to the model it is used in, so `cls.objects.filter(...)` in a classmethod of `Box` is checked against `Box`. a lookup written as an expression names the fields of those models the same way
- a relation an abstract model declares belongs to each model django copies it to. django copies a field to a model unless the model's own body binds its name, or a class before the abstract model in the model's mro already has it, so a model that inherits the abstract model through a concrete parent first has the parent's relation rather than one of its own

### lookups written as expressions

django's `__` lookups can be written as ordinary expressions:

```by
Book.objects.filter(author.name == "Ursula", published > date(1970, 1, 1))
```

→

```python
Book.objects.filter(author__name="Ursula", published__gt=date(1970, 1, 1))
```

`filter`, `exclude`, `get` and `aget` take them. a path joins with `__`, so `author.name` traverses the relation and `published.year` is django's date transform, and each operator spells its lookup:

| expression | keyword    |
| ---------- | ---------- |
| `a == v`   | `a=v`      |
| `a > v`    | `a__gt=v`  |
| `a >= v`   | `a__gte=v` |
| `a < v`    | `a__lt=v`  |
| `a <= v`   | `a__lte=v` |
| `a in v`   | `a__in=v`  |

the leading name is a field, so it is checked and it has a type: `author` is an `Author`, `published` is a `date`, and a segment that names no field is reported exactly as the keyword form's is. the value is checked against the field the same way too.

an editor reads a path as fields too: going to a segment's definition or declaration opens the field it names, so `author` opens `Book.author` and `name` opens `Author.name`. `pk` opens django's own `pk` on `Model` — the only declaration of that name — rather than whichever field the primary key turns out to be, which the model may not declare at all. a json key is an arbitrary string that nothing declares, and a refused expression keeps whatever its name meant without the DSL, so neither leads anywhere

a `JSONField` holds arbitrary json rather than fields, so a subscript indexes into one — django's key and index transforms:

```by
Doc.objects.filter(data["key"] == 1, data["a"]["b"] > 2, data[0] == 3)
```

→

```python
Doc.objects.filter(data__key=1, data__a__b__gt=2, data__0=3)
```

a string subscript is an object key, an integer one is an array index, and the operators apply on top of either. every key is legal json, so nothing is reported for one — just as nothing is reported for the keyword form's `filter(data__anything=1)`

resolution is a *last* fallback, so nothing that resolves today changes meaning. a name bound anywhere in the lexical chain — a local, a parameter, a module global, a builtin — keeps it, and the comparison stays an ordinary one the method takes positionally:

```by
def search(title: str):
    Book.objects.filter(title == title)   # the parameter, compared to itself
    Book.objects.filter(id == 1)          # `id` is the builtin — write `pk == 1`
```

everything else passes through untouched: `filter(Q(a=1) | Q(b=2))`, `filter(**kwargs)`, and an already-written `filter(author__name="x")` all mean what they always did.

an expression that cannot be read as a lookup is left exactly as written, which leaves its leading name an `unresolved-reference` — the feature never quietly changes a query. these are the refusals:

- `!=`. django has no `__` spelling for it: it writes `.exclude(a=1)` or `~Q(a=1)`, both of which change the method being called
- a chained comparison (`1 < a < 5`), a reversed one (`"x" == title`), or a call on the left (`title.upper() == "X"`)
- a lookup before an argument that stays positional, and two lookups that would spell the same keyword — python rejects both
- the `*_or_create` family, whose first positional parameter is `defaults`
- a subscript on anything but a `JSONField` — `title["k"]` on a `CharField` is a `FieldError` at runtime. `ArrayField` and `HStoreField` carry key and index transforms too, but they are postgres-only and are not read here yet
- a subscript django cannot be handed as a keyword: a key held in a variable, a slice, a negative index, a key that is not spellable inside an identifier (`data["a b"]`), and one holding the `__` separator
- a numeric *string* key. django tries `int()` on every segment, so `data__0` is the index — `data[0]` asks for it, and `data["0"]` has no spelling of its own
- a key that collides with one of django's lookups on `JSONField`: `exact`, `in`, `isnull`, `range`, the comparisons, the string lookups, and the `has_key` family. django reads the last segment of a keyword as a lookup when the field has one by that name, so `data__gt=1` asks for `data > 1` rather than for the key `"gt"`
- a dot after a subscript (`data["a"].b`). the dotted part of a path names the field; the subscripts index into it

### class-body field-name lists

several django and drf constructs spell model field paths as a class-body list of plain strings, which the stubs type as `list[str]`. each literal entry is resolved against the model the declaring class names:

- a concrete model's `Meta.ordering` — `order_by` syntax, so a leading `-` and `?` are legal. django reports a bad entry itself, as `models.E015`, and only on the models it registers, so the ordering of an abstract model, or of one whose abstractness can't be told, is left alone
- a concrete model's `Meta.indexes`, `Meta.unique_together` and `Meta.constraints`: the `fields` and `include` of each `Index` and `UniqueConstraint`, and each name of each `unique_together` group. django's system checks require a field the model declares, or its attname (`models.E012`), and not a many-to-many one (`models.E013`), so `pk`, a reverse relation and a `__` path are reported. an index may order a field descending with a leading `-`. an expression's references, and the fields of an index or constraint class with an `__init__` of its own, are not read
- a drf `ModelSerializer`'s / a `ModelForm`'s `Meta.fields` and `Meta.exclude`, against `Meta.model`. drf builds a read-only property field for a non-field attribute, so a model method, a property, `pk` and an `<fk>_id` attname are all legal, as is a field the serializer declares itself. `"__all__"` is a sentinel
- a `ModelForm`'s `Meta.fields`, and the `fields` of an edit view's form, naming a field that isn't editable: django's `fields_for_model` raises a `FieldError` for a field given `editable=False`, one `auto_now` or `auto_now_add` makes so, and a `BinaryField` not given `editable=True`, even where the form declares a field of that name. completion leaves those fields out there
- a drf view's `ordering_fields`, `search_fields` and `filterset_fields`, against the model its own `queryset` is a queryset of. a `search_fields` entry may carry one of `SearchFilter`'s `^`, `=`, `@`, `$` prefixes
- a `ModelAdmin`'s `list_display`, `list_filter`, `search_fields`, `readonly_fields`, `list_editable`, `list_select_related`, `ordering`, `date_hierarchy`, `raw_id_fields`, `autocomplete_fields`, `filter_horizontal`, `filter_vertical`, and the keys of `radio_fields` and the keys and values of `prepopulated_fields`, against each model a registration in the admin's own module names: `@admin.register(Post)` on the class, `admin.site.register(Post, PostAdmin)` or the `register` of an `AdminSite` of the project's. django's admin checks report a name of nothing (`admin.E108`, `E116`, `E035`, `E121`, `E033`, `E127`, `E002`, `E037`, `E019`, `E022`, `E027`, `E030`), and the changelist raises a `FieldError` for a `search_fields` or `list_select_related` entry it can't resolve. `list_display` and `readonly_fields` may also name an attribute of the model or of the admin, and `list_filter`, `date_hierarchy`, `search_fields` and `list_select_related` take a path through relations. each entry is checked on its own, so a callable or a `(field, filter)` pair beside it changes nothing. an admin registered nowhere in its own module, one whose registration may not run, a project that doesn't install the admin app, and an admin defining its own `__init__` or `__getattr__` (for the attribute half), `get_search_results` or `get_list_select_related` are left alone. an entry of `list_display_links` that isn't one of `list_display` is reported (`admin.E111`), unless the admin gives its own `get_list_display`. in `fields`, a many-to-many field with a through model of its own is reported (`admin.E013`) where `fieldsets` is unset or empty, no name is given twice and `readonly_fields` doesn't hold it, and where the admin's methods making the change form are django's, so is a name the form's `get_form` raises a `FieldError` for: neither a field of the model nor one the admin's form declares, or a field that isn't editable. such a many-to-many field is reported in the `fields` of each of `fieldsets` too (`admin.E013`), passing over a pair the admin checks refuse on their own (`admin.E008` to `E012`), and where `fieldsets` is set, a name in the `fields` of any of its pairs that `get_form` raises a `FieldError` for is reported as it is in `fields`, unless a pair is one `get_form` can't flatten. `get_form` flattens a list of names there as it does a tuple, but the admin checks look a list up as one name and raise `TypeError`, so a list the checks reach in `fields` or `fieldsets` is reported. `exclude`, and the kind of field a name gives otherwise (`admin.E003`, `E109`) are not read

nothing is reported unless the model is certain. a serializer without a `Meta.model`, a view that builds its queryset in `get_queryset`, and a list holding any non-literal element are all left alone

`source="author.name"` on a serializer field is deliberately **not** checked: drf resolves it with `getattr` at serialization time against whatever object it is handed, which is routinely an annotated row or a dict rather than an instance of `Meta.model`

### drf view and serializer specialization

`djangorestframework-stubs` declares the drf bases generic over the model, but real drf code names the model in the class body rather than writing `ListAPIView[Book]`. the model the class body names is substituted for the type argument nobody writes:

- a view's `get_queryset()` and `get_object()`, from the model its own `queryset` is a queryset of
- a view's `get_serializer()` and `get_serializer_class()`, from the `serializer_class` it names
- a `ModelSerializer`'s `save()`, `create()` and `update()`, from `Meta.model`

```by
class BookViewSet(viewsets.ModelViewSet):
    queryset = Book.objects.all()
    serializer_class = BookSerializer

view.get_queryset()      # QuerySet[Book, Book], was QuerySet[Unknown, Unknown]
view.get_serializer()    # BookSerializer, was BaseSerializer[Unknown]
serializer.save()        # Book, was Unknown
```

a view or serializer that *does* write its type argument keeps it — the substitution only fills a position that carries no information today. anything the class body does not say plainly is left alone: a queryset built in `get_queryset`, a `serializer_class` chosen in `get_serializer_class`, a serializer with no `Meta.model`, and your own override of any of these methods

`.data` and `.validated_data` stay `Any` on purpose — see below

### generic views, model forms and model admins

`django-stubs` declares django's generic views, `ModelForm` and `ModelAdmin` generic over the model, but writing `DetailView[Post]` raises on plain django, which gives its classes no `__class_getitem__`. a base written without its type argument is read at the model django reads off the class:

- a `DetailView`, `ListView`, `UpdateView`, `CreateView` or `DeleteView`, at the `queryset` its `get_queryset()` reads, or else the `model`. an edit view's form is its `form_class`, or else the `ModelForm` of the model that `modelform_factory()` makes
- a `ModelForm`, at the `model` of its `Meta`, which may be inherited, as `ModelFormMetaclass` reads it
- a `ModelAdmin`, at the models the registrations that run as django is set up name it for: `@admin.register(Post)`, `admin.site.register(Post, PostAdmin)` or the `register` of an `AdminSite` of the project's, in the modules django imports, which are each installed app's `admin` module, what an app config's `ready()` runs, the urlconf, and the modules those import. the site makes an instance of the admin for each model, so an admin registered for `Post` and `Page` is read as `ModelAdmin[Post | Page]`

```python
class PostDetail(DetailView):
    model = Post

    def get_context_data(self, **kwargs):
        self.object              # Post, was Unknown
```

where django's answer can't be read off the class, the base stays as it is written: a `get_queryset()` or `get_form_class()` of the class's own, a `queryset` and a `model` naming different models, a form with no `Meta.model`, and an admin registered nowhere, only in a module django doesn't import, or by a registration that may not run. so is an admin the project's code hands to anything else, which may register it for any model: a function, even one that registers it, a list, another name, a decorator, or a metaclass or a base's `__init_subclass__` of the project's, which python hands each class it makes. testing against the class, reading its attributes, inheriting from it or naming it in an annotation hand it to nothing. where a registration whose admin class can't be read may run, or a call that may register any admin class, as a method of a site class of the project's does, no admin of the project is read. a call of what can't be told, such as a library's call of an optional dependency that isn't installed, registers only an admin class it is handed. in a `.by` file the model is the type checker's alone: the transpiled class keeps its base as written

### settings

`django.conf.settings` answers every name through `__getattr__`, so the stubs can only say `Any`. your settings module is ordinary python sitting in your project, and `manage.py` says which module it is, so a setting the module assigns is read off it:

```by
from django.conf import settings

settings.ROOT_URLCONF   # str
settings.DEBUG          # bool
settings.MY_OWN         # whatever your settings module assigns it
```

the module comes from the `DJANGO_SETTINGS_MODULE` your own scripts assign — `manage.py` first, then `wsgi.py` or `asgi.py`. nothing is guessed: a project that configures settings with `settings.configure()`, or names the module only in its environment, gets today's `Any` for every setting

a split-settings layout is read through its star import, so `from .base import *` in the module `manage.py` names brings `base`'s settings along, those its `__all__` lists where it has one

hovering a setting, a name the settings module binds or `settings.NAME`, shows django's default for it from `django.conf.global_settings`, and whether the settings module sets it

a value the settings module gives a setting that django refuses is reported as `invalid-setting-value`, at the assignment that gives it, in the settings module or in the module it takes the setting from by a star import:

```py
ALLOWED_HOSTS = "*"  # error: django requires a list or a tuple
```

the settings django's `Settings` requires to be a list or a tuple are read off the installed django (`ALLOWED_HOSTS`, `INSTALLED_APPS`, `LOCALE_PATHS` and the rest), and a string, a path, a number, `None` or a dict given to one is reported. so is a `STATIC_URL` or `MEDIA_URL` that doesn't end with a slash, which django's system checks refuse as `urls.E006`, unless `SILENCED_SYSTEM_CHECKS` names the check. and so is an `AUTH_USER_MODEL` not of the form `app_label.model_name` where `django.contrib.auth`, or a config of the project's inheriting its `AuthConfig`, is installed, which raises `ImproperlyConfigured` as django sets the app up. only a value the module certainly holds once it has run is checked: one read from the environment, one python may or may not assign, and one an augmented assignment makes are left alone

the dotted paths django imports are read as the code they name: in `MIDDLEWARE`, `INSTALLED_APPS`, `WSGI_APPLICATION`, `ROOT_URLCONF`, `AUTHENTICATION_BACKENDS`, `DEFAULT_AUTO_FIELD`, `PASSWORD_HASHERS`, `AUTH_PASSWORD_VALIDATORS`, the `BACKEND` of `TEMPLATES`, `CACHES` and `STORAGES`, and the other settings that name code by path. go to definition on a path goes to the class, function or module django imports, and on a segment before the last to that module. completion inside one offers the modules, and the members, that can follow the text before the cursor, and an `INSTALLED_APPS` entry offers a module's app configs. a path that names nothing python can import is `invalid-setting-value`:

```py
MIDDLEWARE = ["django.middleware.common.CorsMiddleware"]  # error: module `django.middleware.common` has no member `CorsMiddleware`
```

a path is resolved as python imports it in your environment, as `unresolved-import` resolves an import. a module with a module-level `__getattr__`, or one that writes its globals by any name, is left alone, and so are the `OPTIONS` of a template backend other than django's `DjangoTemplates` and `Jinja2`, which read them as they choose. `LOGGING` and `DATABASES` aren't read: the standard library's `dictConfig` resolves the classes of `LOGGING` by rules of its own, and django renames an `ENGINE` before it imports it

these stay `Any` on purpose:

- a setting whose value is a container. `DATABASES = {"default": {...}}` infers `dict[str, dict[str, str]]` from what one deployment happens to hold, and django's contract is that anything may read and write keys the literal never mentions — `settings.DATABASES[alias]["TEST"]["USER"]` is django's own code
- a setting your module does not assign, even one `django.conf.global_settings` gives a default for. django's own code is written to survive a settings module putting anything in them, and typing them turns that defensive code into errors
- writing a setting. `settings.DEBUG = 1` is what `override_settings` does, and it is checked no more strictly than before

### template and route names

a template or a route named in python is looked up the way django looks it up, and a name django would not find is reported where it is written:

```by
def post(request):
    return render(request, "blog/psot.html")  # error: no template named `blog/psot.html`


class PostView(TemplateView):
    template_name = "blog/psot.html"  # error: no template named `blog/psot.html`
```

- a template name given to `render`, `render_to_string`, `get_template`, `TemplateResponse` or `SimpleTemplateResponse`, a view's `template_name` and `as_view(template_name=...)`. a list of names, as `select_template` takes, is reported where none of them is there

- a route name given to `reverse`, `reverse_lazy`, `redirect` or `resolve_url`, under the namespace it is named with: `reverse("blog:show")` reports `` no route named `blog:show` `` where the route is `blog:detail`. what `redirect` and `resolve_url` take for a url, a string holding a `/` or a `.`, is not a route name

- a redirect view's `pattern_name`, in its class body or given to `as_view()`, which `RedirectView` reverses where its `url` is unset: a class that sets `url`, or has a `get_redirect_url()` of its own, is left alone. the arguments it reverses with are those of the request, so only the name is checked

- a login page named by its route, which `django.contrib.auth` hands to `resolve_url`: the `login_url` of `login_required`, `user_passes_test`, `permission_required` and `redirect_to_login`, and of a view class of the auth mixins, in its body or given to `as_view()`; and the `LOGIN_URL`, `LOGIN_REDIRECT_URL` and `LOGOUT_REDIRECT_URL` a settings module sets, reported where it sets them. as for `resolve_url`, a string holding a `/` or a `.` is a url. a view that raises `PermissionDenied` rather than redirect (`raise_exception`), or decides its login page itself (`get_login_url()`, `handle_no_permission()`), is left alone. like a view's `template_name`, each is reported whether or not a request ever takes it to the login page, and a setting whether or not anything reads it

- the arguments a route is reversed with, the `args` and `kwargs` of `reverse` and `reverse_lazy` and what `redirect` and `resolve_url` are given after the name, against the pattern the route is written with and every pattern it is included under: `redirect("detail", 1, 2)` reports `` `detail` takes 1 argument, not 2 `` and `reverse("detail", kwargs={"id": 1})` reports `` `detail` takes no argument named `id` ``. only how many arguments and which names are checked, never a value, and where several routes share the name the arguments are wrong only where none of them takes them

each of these calls is told by the function it calls, wherever that is imported from and whatever it is named there: `from django.urls import reverse as r` makes `r("blog:show")` a route name, `shortcuts.render(...)` after `from django import shortcuts` a template name, and a function of the project that happens to be named `reverse` nothing

a name is reported only where django itself raises, so nothing is said until everything django would search is written out. for a template that is the settings: every engine is django's own and names no `loaders`, every one of its `DIRS` is an absolute path such as `BASE_DIR / "templates"` or `f"{BASE_DIR}/templates"`, every installed app can be found, and nothing in the project overrides `TEMPLATES` or `INSTALLED_APPS`. an f-string is read where each part interpolated into it is a string or a path the settings write out, with no conversion but `!s` and no format spec, and a path only where pathlib and `os.path` write it the same: `f"{BASE_DIR / 'tem/'}plates"` is `.../templates` to one and `.../tem/plates` to the other, so it is not read. a `DIRS` written as such an f-string is read for the names a template gives `{% extends %}` and `{% include %}` too. a view class is read where `TemplateResponseMixin` alone picks its template: a class with its own `get_template_names()`, and a list view, which adds a name made from its model, are left alone

for a route it is the url tree under `ROOT_URLCONF`: every `urlpatterns` is a list of `path()`, `re_path()` and `include()` calls with the names written out, added to with `+=`, `append` or `i18n_patterns()` at most. patterns a function builds or a router lists may name anything, so they leave every name unreported: every name of the tree, or only the names under their namespace where they are included with one. the admin is such a namespace. so does a `urlpatterns` another module changes, as an app's `ready()` that appends to `urls.urlpatterns` does: only a url configuration that imports the list and adds to it in place is read with it. a url configuration a test names with `override_settings(ROOT_URLCONF=...)` or `pytest.mark.urls` is searched beside the settings' own, a route being missing only where each of them misses it, and a `reverse(..., urlconf=...)` is left alone

django reverses under another url configuration where a middleware gives the request one, with `request.urlconf` or `set_urlconf()`, so the middleware are read for that: every one `MIDDLEWARE` names in any settings module, the classes it inherits from, and the modules those import, in the project and in the packages it installs. django's own middleware give a request none. a middleware that does, a `MIDDLEWARE` that isn't a list written out, one a test overrides, and a middleware or a module it imports that can't be found each leave every route name unreported

arguments are read where they are written out at the call, and a route takes anything where its pattern can't be read the way django reads it: a route or a `kwargs` that is computed, a regular expression django's own reverser gives up on

### the user model

the model `AUTH_USER_MODEL` names is the user model wherever django-stubs spell it, as it is for django:

```by
from django.conf import settings
from django.contrib.auth import get_user_model
from django.db import models
from django.http import HttpRequest

get_user_model()        # type[Customer], for AUTH_USER_MODEL = "accounts.Customer"

def view(request: HttpRequest):
    request.user        # Customer | AnonymousUser
    if request.user.is_authenticated:
        request.user    # Customer

class Note(models.Model):
    owner = models.ForeignKey(settings.AUTH_USER_MODEL, on_delete=models.CASCADE)

Note().owner            # Customer
```

without an `AUTH_USER_MODEL` of its own a project's user model is django's `auth.User`. the model is found where django finds it, in the `models` module of the installed app the setting's label names. where it can't be found there — no settings module, a value that can't be read, a label no installed app has — the stubs' `AbstractBaseUser` stands

the stubs spell the user model in a few places where django's own value differs: the `Meta.model` of `UserCreationForm` and `UserChangeForm` is django's `User`, whatever the setting says

### transpilation compatibility

- `optional?.chaining` works across nullable relations: `author?.birthday?.year`
- lazy imports work correctly with model registration
- soundness checks work in model methods

## required setup

django has no type annotations, so you need `django-stubs`. install it as a dev dependency:

```sh
uv add django-stubs
```

basedpython will notify you if django is installed without django-stubs.

without them, a relation's keywords are still read as django reads them, those a field's constructor hands on to the one it extends through `**kwargs` included: `OneToOneField(..., related_name="bio")` names the accessor `bio`, as with the stubs. a manager accessor, `author.book_set`, is there but `Unknown`, as django builds its class when it adds the accessor and only the stubs describe it

## limitations and workarounds

### custom field types

custom fields without explicit types degrade gracefully — they'll be `Unknown` to the type checker. you can annotate them:

```by
from django.db import models

class CustomField(models.Field)

class MyModel(models.Model):
    custom: CustomField = CustomField()  # type: CustomType
```

### reverse accessors and the settings module

a relation declared in one module adds its reverse accessor, and its lookup name, to a model of another, as django does: `author.book_set` resolves wherever `Book` is declared, and `Author.objects.filter(book__title="x")` checks. a `to` written as a string, `"library.Author"` or `"Author"`, is resolved by app label, as django's app registry resolves it

which relations count is read from your settings module, the one `manage.py` names: the modules of each installed app that django imports as it is set up, and what those import. a relation declared in a module only the url tree imports is given too, but as one django may not have registered yet

a name a model lacks is reported only where every installed app can be read. without a settings module the project names, or with an `INSTALLED_APPS` that holds a value that can't be read, an app the checker doesn't know of may declare a relation to any model, so `author.name` and `filter(name="x")` are not reported there

### dynamic model construction

models created dynamically (e.g., via `type()` or factories) don't check. stick to class definitions.

### drf `many=True` at the constructor

`BookSerializer(data=[...], many=True)` builds a `ListSerializer` at runtime, so its `save()` returns a *list* of models. the stubs describe none of that — `many` is an ordinary `bool` parameter and the constructed type is the serializer class either way — so `save()` reads as one model:

```by
for book in BookSerializer(data=payload, many=True).save():  # `Book` is not iterable
```

writing `ModelSerializer[Book]` by hand has always read the same way; the model resolved from `Meta.model` just makes it read that way without the annotation. going through the view (`self.get_serializer(data=payload, many=True)`) is not affected — a `many=` argument there is visible, so nothing is claimed about the result

### drf `.data` and `.validated_data`

both stay `Any`. their key sets look like they follow from `Meta.fields`, and they don't:

- `validate()` may add, drop or rename any key, and returning a rewritten dict is the documented way to do cross-field validation
- `save(**kwargs)` merges its keywords into what `create()` receives
- `to_representation()` may add keys to `.data`
- a key is a field's `source`, not its name, and a dotted `source="author.name"` restructures the dict entirely
- `.data` on a serializer built from `data=` holds only the validated subset, while `.data` on one built from an instance holds every field
- `many=True` makes both a list

a `TypedDict` is closed, so every one of these turns correct code into an error. `Any` reports nothing, which is the right answer here

### a queryset class written without its model in an annotation

`class BoxQuerySet(models.QuerySet)` is generic over the model, so an annotation that writes it without a type argument, `def heavy(boxes: BoxQuerySet)`, is a queryset of an unknown model: `missing-type-argument` reports it, and lookups through it go unchecked. write the model, `BoxQuerySet[Box]`. the same goes for a manager class written without its model

### querysets from `values()` and `annotate()`

```by
counted = Post.objects.annotate(n=Count("tags"))
for post in counted:
    post.n  # fine
list(counted)[0].n  # error: `Post` has no attribute `n`
```

a row knows the names `annotate()` added where the queryset's own method gives it, `in_bulk()` among them, or the queryset is iterated or indexed. a function that takes any iterable, as `list()`, `iter()` and `sorted()` do, reads its rows as the queryset's class declares them, which is the model alone. a name `annotate()` adds that the call doesn't write, `annotate(**names)`, isn't on a row. read such a name with `getattr(post, "n")`, or select it with `values("n")`

the names are part of the type the call returns, so an annotation that names the queryset without them loses them:

```by
def newest(posts: models.QuerySet[Post]):
    posts.order_by("n")  # error, whatever queryset is passed

class PostQuerySet(models.QuerySet[Post]):
    def counted(self) -> Self:  # leave the return type out and the names are kept
        return self.annotate(n=Count("tags"))
```

`django_stubs_ext.WithAnnotations[Post]` reads as `Post`, so `QuerySet[WithAnnotations[Post]]` doesn't bring them back. the names are also lost by a slice (`counted[:5]`), by a variable that holds an annotated queryset on one path and a plain one on another, and by a `@final` queryset class

`extra()` returns a queryset of its receiver's class, model and rows, as `all()` does. each key of a `select` dict display is a name `order_by()`, `values()`, `values_list()`, `earliest()` and `latest()` take, which `filter()` and the other methods refuse, and an attribute of the rows, typed `Unknown`. a `select` that isn't a dict display has names that aren't known to the methods that take one, and gives the rows no attributes

a `values()` row is a `dict[str, Any]` once it has a name the chain added, and the row of `values_list()` is `Any` unless every column is a field. a row of `values_list("title", "pages", named=True)` is an instance of the named tuple class `Row` django makes of the fields' names, so `row.title` is a `str` and `row.title` is reported. a field given twice, which django renames, leaves the row `Any`

## incompatible patterns

**`init` shorthand or `data class` modifier**

django uses a metaclass for instrumentation. declaring your own `__init__` or stacking `@dataclass` conflicts with this and breaks at runtime. you'll get an error:

```by
class User(models.Model):
    name = models.CharField(max_length=100)

    init(name: str):  # error: conflicts with django's __init__
        self.name = name
```

**use:** let django synthesize the constructor. custom initialization logic goes in `__init__` defined with a normal `def` statement if needed (though this is rarely necessary).

## examples

basic model:

```by
from django.db import models

class Author(models.Model):
    name = models.CharField(max_length=100)
    email = models.EmailField(null=True)

    class Meta:
        ordering = ["name"]
```

foreign keys and relationships:

```by
class Book(models.Model):
    title = models.CharField(max_length=200)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)
    published = models.DateField(null=True)

    class Meta:
        unique_together = ["title", "author"]

book = Book(title="Example", author=author_instance)  # checks correctly
```

queries with lookup validation:

```by
def get_recent_books_by_author(author: Author) -> list[Book]:
    return list(Book.objects.filter(
        author=author,
        published__year=2024,
        title__icontains="python"
    ))  # all lookups validated
```

optional chaining in views:

```by
def get_author_email(book_id: int) -> str | None:
    book = Book.objects.get(id=book_id)
    return book.author?.email  # checks correctly
```

## templates

django template files get their own language support in the editor — completions, go-to-definition and semantic highlighting, all joined up with the models, views and urls described here. see [django templates](django-templates.md).

a template django would refuse to compile is reported where the mistake is written, rather than when a request first loads it:

```django
{% block title %}{{ title|default }}{% endblock header %}
{# error: filter `default` needs an argument #}
{# error: this closes nothing: the block open here is `title` #}
```

- an `{% endblock %}` naming another block, a block name used twice in one template, a `{% block %}` or an `{% extends %}` without its one argument, and an `{% extends %}` that is not the first tag, is written twice or is inside another tag
- a filter given an argument its function has no parameter for, or not given one it needs, in a `{{ }}`, in a tag's arguments and in `{% filter %}`, which also refuses `escape` and `safe`. what a filter takes is read from the function registered under its name, django's or a library's: the last one registered, where a library registers the name more than once, each at the top of its module and outside any statement that may not run it
- an `{% else %}`, `{% elif %}` or `{% empty %}` where the tag open there does not take one, an `{% elif %}` after the `{% else %}` included
- an empty `{{ }}` or `{% %}`, text django cannot read after a variable, a name or an attribute that starts with an underscore, and a string that is never closed
- a `{% for %}` that is not written `for x in y`, and a condition `{% if %}` or `{% elif %}` cannot read
- a `{% with %}` that binds nothing, and what `{% include %}` and `{% url %}` do not take after their first argument
- the arguments of `now`, `firstof`, `cycle`, `resetcycle`, `templatetag`, `autoescape`, `widthratio`, `regroup`, `lorem`, `partialdef` and `load ... from`
- the arguments of the tags of django's `i18n`, `static`, `l10n`, `tz` and `cache` libraries, and anything but text and variables inside a `{% blocktranslate %}`
- the arguments of a tag a library of the project or of a package registers with `simple_tag`, `inclusion_tag` or `simple_block_tag`, read from the parameters of its function the way django reads them: too many positional arguments, a keyword argument it has no parameter for or is given twice, a positional argument after a keyword one, and a parameter without a default given nothing. a tag a library registers more than once, with any of these or with `tag`, is read as its last registration registers it, where each is at the top of its module and outside any statement that may not run it
- a `{% load %}` of a word no library has the name of. `load` splits its arguments on spaces, so `{% load "t u" %}`, `{% load 1 %}` and `{% load 'a %}` name no library
- a block left unclosed and a closing tag that closes nothing, paired the way django's parser pairs them: a named `{% verbatim v %}` ends only at `{% endverbatim v %}`, `{% empty c %}` ends a `{% for %}` without being its `empty`, a tag broken across lines is text, and a library's block tag ends at its `end_name`
- a tag or a filter nothing loaded registers, where django looks it up: a filter in `{{ }}`, in `{% filter %}` and in an argument a tag compiles as an expression, but not in one it takes as text, such as `{% now 'Y'|nope %}`, and a tag wherever it is written, inside a library's block tag too. a name a library the template doesn't load registers is reported with the `{% load %}` it needs
- a library's tags and filters are read whether it registers them as decorators or by calling `Library`'s methods, as `register.filter("shout", shout)`, `register.filter(shout)`, `register.filter(name="shout", filter_func=lambda value: value)`, `register.tag("called", do_called)` and `register.simple_tag(greet, name="hi")` do. `inclusion_tag` registers nothing until its decorator is applied, so `register.inclusion_tag("card.html", card)` registers no tag. the library is read through every name the module binds it to once, as `lib = register` or `register = lib`, and a registration in a function's body, wherever the function is defined, may be made

each of these is what django raises `TemplateSyntaxError` for, read from the function django registers for the tag or the filter. a template is read only where the settings say one of django's own engines compiles it, and only as far as a tag with a parser of its own or a library that cannot be read in full: what follows one may be read by it in a way nothing here knows

## running tests

an editor runs a django project's tests with `manage.py test`, and with pytest where
something sets django up for it, such as pytest-django. which one is in `by/testItems`'
answer for each file, with the `manage.py` of the project the file is in, and the run's
results come from `by run manage test` itself: see
[running tests in an IDE](../features/editor.md#running-tests-in-an-ide)

## running management commands

a test case and its test methods, a migration and an app's models module carry
code lenses that run `manage.py` — `test`, `makemigrations`, `migrate`,
`sqlmigrate` — from the directory `manage.py` is in. a lens's command is
`ty.runManageCommand`, its one argument
`{ "manage": "/path/to/site/manage.py", "arguments": ["test", "blog.tests.BookTest"] }`,
naming the `manage.py` the lens was offered for, so that with several projects
open each runs its own. a file that is no project's `manage.py` is refused. the
command answers at once, `null`, with the command running in the background

the command runs through `by run`: `by run manage.py test blog.tests.BookTest`.
python never imports a `.by` module, so the command then sees the project's `.by`
models, and what it writes — the migration `makemigrations` makes — lands in the
project, where it runs (see [`by run`](../cli-reference.md#by-run)). a project
with no `.by` source runs as python runs it. `by run` is started in `manage.py`'s
directory, so the project is the one it finds from there, and a `pyproject.toml`
beside `manage.py` makes the django project one of its own, whatever the
workspace around it holds, and the interpreter is the one `by run` finds for that
project — its `environment.python`, an activated environment, or its `.venv`. an
environment chosen in the editor, such as the python extension's active
environment, is one `by run` cannot find, so it is passed on, as
`by run --python /path/to/env manage.py test`. what `by run` cannot run, a
project whose configuration it cannot read among them, it says, as the outcome
of the command

everything the command writes goes to the editor's log, as
`window/logMessage`. when it has finished, what came of it is shown, as
`window/showMessage`:
`by run manage.py makemigrations blog in /path/to/site succeeded: No changes detected`,
with `Info`, or `by run manage.py test blog in /path/to/site failed (exit status: 1): …`,
with `Error` — the command, the directory it ran in, the outcome, and the last
line the command wrote, on either stream. that line is
the command's own, read as it is: django's test runner writes
`Destroying test database for alias 'default'...` after its summary when a test
used the database, so that is the line shown for it, and the summary is in the
log. the command runs with `PYTHONUNBUFFERED` set, so
that a line it writes on stdout is read when it writes it rather than when it
exits, and with no standard input: a command that asks a question, as
`makemigrations` asks whether a field was renamed, reads no answer. `by run` exits as the
command did, so its outcome is the command's

a command the server will not run — one that needs a terminal, such as
`runserver` or `shell`, one no lens offers, or any of them in a workspace the
editor does not trust, since the command runs the workspace's code, or in a
project with no `manage.py` — is
refused: the click is answered as any other is, and the reason is shown with
`Error` and logged, with every cause behind it. a command refused for what it is
is handed back as the command line to run it with, the one the lens would have
run, and the directory to run it in: `by run manage.py runserver`. the line is
not quoted for a shell, so a path with a space in it has to be quoted to be run

## see also

- [django templates](django-templates.md) — editor support for template files
- [django documentation](https://docs.djangoproject.com/)
- [django-stubs](https://github.com/typeddjango/django-stubs)
- framework compatibility matrix in the [frameworks overview](index.md#basedpython-features-and-framework-compatibility)
