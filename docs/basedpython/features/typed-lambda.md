# typed lambda

the parameters of a lambda can have annotations, in parentheses. the return type can be annotated too:

```by
a = lambda (a: int, b: int) -> int: a + b
```

transpiles to:

```python
a = lambda a, b: a + b
```

the annotations are used by the type checker, and removed from the output:

```by
f = lambda (x: int) -> str: str(x)

f("not an int")  # error: expected `int`, found `"not an int"`
```

every kind of parameter is supported:

```by
f = lambda (x: int, y: str = "hi") -> bool: x > 0
g = lambda (*args: int, **kwargs: str) -> None: None
h = lambda (a: int, /, b: str, *, c: float) -> int: 0
```

an editor shows the inferred type of a parameter without an annotation as an inlay hint:

```by
apply(lambda x⟨: int⟩: str(x))
```
