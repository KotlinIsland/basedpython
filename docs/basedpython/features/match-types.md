# match types

a type alias can choose its value by matching on its type arguments:

```by
type NDTuple[T, *Shape: int] = match *Shape:
    case ():
        T
    case (Dim, *Rest):
        (NDTuple[T, *Rest],) * Dim


class Array[T, *Shape]:
    init(data: NDTuple[T, *Shape])


Array[int, 2, 3](((1, 2, 3), (4, 5, 6)))  # ok
Array[int, 2, 3](((1, 2), (4, 5, 6)))     # error: [invalid-argument-type]
```

`NDTuple[int, 2, 3]` is the nested tuple `((int, int, int), (int, int, int))`

## syntax

```text
match_type ::= "type" NAME [type_params] "=" "match" subject ":" NEWLINE
               INDENT case_block+ DEDENT
case_block ::= "case" pattern ":" type_expression
```

the subject is a type. `match *Shape:` matches the elements of a type variable tuple

the cases are tried in order, and the first one that matches gives the type. a case cannot have
an `if` guard

## patterns

| pattern                  | matches                                                             |
| ------------------------ | ------------------------------------------------------------------- |
| `()`, `(A, B)`, `[A, B]` | a tuple type of exactly that length                                 |
| `(A, *Rest)`             | a tuple type of at least that length; `Rest` captures the remainder |
| `Name`                   | anything, and captures it                                           |
| `_`                      | anything                                                            |
| `2`, `"s"`, `b"s"`, `-1` | that literal type                                                   |
| `None`, `True`, `False`  | that type                                                           |
| `A \| B`                 | either pattern                                                      |

a name in a pattern is always a capture, as in a `match` statement, so `case int:` matches
anything and calls it `int`

class patterns and mapping patterns are errors (`invalid-type-form`)

a capture can only be used in its own case:

```by
type Bad[*Ts] = match *Ts:
    case (A,):
        A
    case (B, C):
        A  # error: [unresolved-reference]
```

a pattern cannot capture the same name twice, and the alternatives of a `|` have to capture the
same names:

```by
type Dup[*Ts] = match *Ts:
    case (A, A):  # error: multiple assignments to name `A`
        A

type Uneven[*Ts] = match *Ts:
    case (A,) | (B, C):  # error: alternatives must all bind the same names
        (A, B, C)
```

## recursion

a match type can use itself, as `NDTuple` does. each use should make the subject smaller. one
that never ends has the type `Unknown`:

```by
type Grow[*Ts] = match *Ts:
    case ():
        int
    case (A, *R):
        Grow[A, *R, A]


x: Grow[int, str]  # `Unknown`
```

## when no case can be chosen

type arguments that match no case are an error (`invalid-type-arguments`):

```by
type OnlyPairs[*Ts] = match *Ts:
    case (A, B):
        (A, B)


x: OnlyPairs[int]  # error: No `case` of match type `OnlyPairs` matches these type arguments
```

when the type arguments include a type parameter, as in the constructor of `Array` above, the
case is chosen when that type parameter is known

when the shape of the subject is not known, the result is `Unknown`, and later cases are not
tried:

```by
type M[*Ts] = match *Ts:
    case ():
        int
    case _:
        str


x: M[*tuple[int, ...]]  # `Unknown`
```

## bounds on a type variable tuple

the bound in `*Shape: int` applies to each element:

```by
def f(x: NDTuple[int, 2, "three"]): ...  # error: [invalid-type-arguments]
```

see [bounds on a variadic pack](pack-bounds.md)

## transpilation

the alias becomes `object` in the output, because the cases are only used by the type checker:

```by
type NDTuple[T, *Shape: int] = match *Shape:
    case ():
        T
    case (Dim, *Rest):
        (NDTuple[T, *Rest],) * Dim
```

transpiles to:

```python
type NDTuple[T, *Shape] = object
```
