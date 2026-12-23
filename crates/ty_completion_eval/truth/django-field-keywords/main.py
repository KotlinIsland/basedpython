from django.db import models


class Author(models.Model):
    name = models.CharField(max_length=10)


class Book(models.Model):
    title = models.CharField(max_length=10)
    author = models.ForeignKey(Author, on_delete=models.CASCADE)


# a keyword of a lookup names a field of the queryset's model, and ranks
# above every name that only an import would bring in
Book.objects.filter(ti<CURSOR: title>)
# each `__` segment names a field of the model the path before it reaches
Book.objects.exclude(author__na<CURSOR: name>)
# a relation declared to the model is spanned by its query name
Author.objects.filter(bo<CURSOR: book>)
