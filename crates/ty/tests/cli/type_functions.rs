//! What checking a project runs: the body of a `type def`, and only where the program applies it.

use crate::CliTest;

/// Each application of `Runs` that runs makes the file its argument names.
#[test]
fn checking_a_body_applies_nothing() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "main.by",
        r#"
        type def Runs[X]:
            open(X.literal, "w").close()
            return int

        type Alias[T] = Runs[T]

        type def Applies[X]:
            return Runs["applied"]

        type def AppliesAnAlias[X]:
            return Alias["alias"]

        type def InUnion[X]:
            return Alias["union"] | None

        type def InOptional[X]:
            from typing import Optional

            return Optional[Alias["optional"]]

        type def Unites[X]:
            return Alias["left"] | Alias["right"] | None

        type def Intersects[X]:
            return Alias["intersected"] & ~None

        type def Holds[X]:
            fields = {"field": Alias["held"]}
            return fields.get(X.name)

        type def Fields[X] -> (field: int | None):
            return (field: Alias["field"] | None)

        type def Compares[X]:
            return Alias["compared"] <= X

        type def Listed[X]:
            return list[Alias["listed"]]

        type def InAList[X]:
            made = [Alias["in a list"]]
            made.append(Alias["appended"])
            return [Alias[t] for t in ("in a comprehension",)][0]

        type def Defaults[X]:
            def helper(t=Alias["default"]):
                return t

            return helper()

        type def Declares[X] -> Runs[X]:
            return X

        type def DeclaresAnAlias[X] -> Alias[X]:
            return int

        type def AppliesWhatDeclares[X]:
            return (Declares["declared"], DeclaresAnAlias["declared alias"])

        def f(a: Runs["program"]): ...
        "#,
    )?;

    assert_eq!(made_by_checking(&case, &["main.by"])?, ["program"]);
    Ok(())
}

/// Relating a type to a protocol asks for the types of its members.
#[test]
fn checking_a_body_applies_nothing_that_a_member_is_written_with() -> anyhow::Result<()> {
    let case = CliTest::with_file(
        "main.by",
        r#"
        from typing import NamedTuple, Protocol, TypedDict, Union

        type def Runs[X]:
            open(X.literal, "w").close()
            return int

        class HasA(Protocol):
            a: int

        class Calls(Protocol):
            def __call__(self) -> int: ...

        class Holds[T]:
            a: Runs[T]

        class Inherits[T](Holds[T]): ...

        class Called[T]:
            def __call__(self) -> Runs[T]: ...

        class HasADict(TypedDict):
            a: int

        class Row[T](NamedTuple):
            a: Runs[T]

        class Movie[T](TypedDict):
            a: Runs[T]

        class Box[T: HasA]: ...

        type def Intersects[X]:
            return Holds["intersected"] & HasA

        type def Unites[X]:
            return Union[Holds["united"], HasA]

        type def UnitesWithAnOperator[X]:
            return Holds["operator"] | HasA | X

        type def Bounded[X]:
            return Box[Holds["bounded"]]

        type def Compares[X]:
            return Holds["compared"] <= HasA

        type def Returns[X] -> HasA:
            return Holds["returned"]

        type def ReturnsAnHeir[X] -> HasA:
            return Inherits["inherited"]

        type def ReturnsACallable[X] -> Calls:
            return Called["called"]

        type def ReturnsAFunction[X] -> () -> int:
            return Called["called as a function"]

        type def ReturnsARow[X] -> (int,):
            return Row["row"]

        type def ReturnsADict[X] -> HasADict:
            return Movie["dict"]

        def f(a: Runs["program"]): ...
        "#,
    )?;

    assert_eq!(made_by_checking(&case, &["main.by"])?, ["program"]);
    Ok(())
}

/// What an alias of a file that is not checked stands for is not worked out either.
#[test]
fn checking_a_body_applies_nothing_of_another_file() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "runs.by",
            r#"
            type def Runs[X]:
                open(X.literal, "w").close()
                return int
            "#,
        ),
        (
            "aliases.by",
            r#"
            import runs
            from runs import Runs as Other

            type Imported = Other["imported"]
            type OfModule = list[runs.Runs["of a module"]]
            type Through = Imported
            "#,
        ),
        (
            "main.by",
            r#"
            import aliases
            from aliases import Imported, OfModule, Through

            type def Returned[X] -> int:
                return Imported

            type def United[X]:
                return OfModule | None

            type def Complement[X]:
                return ~Through

            type def Listed[X]:
                return list[aliases.Imported]

            type def Attribute[X]:
                return aliases.Through | X
            "#,
        ),
    ])?;

    assert_eq!(
        made_by_checking(&case, &["main.by", "aliases.by", "runs.by"])?,
        <[String; 0]>::default()
    );
    Ok(())
}

/// A class or a variable of a file that is not checked is not asked what it is written with.
#[test]
fn checking_a_body_applies_nothing_that_another_file_is_written_with() -> anyhow::Result<()> {
    let case = CliTest::with_files([
        (
            "shapes.by",
            r#"
            from typing import NamedTuple

            type def Runs[X] -> object:
                open(X.literal, "w").close()
                return int

            class Row(NamedTuple):
                a: Runs["named tuple"]

            class Box[T = Runs["default"]]:
                a: T

            class Ints(list[Runs["base"]]): ...

            value: Runs["value"] = 1
            "#,
        ),
        (
            "main.by",
            r#"
            import shapes

            type def ReturnsARow[X]:
                return shapes.Row

            type def ReturnsABox[X]:
                return shapes.Box

            type def ReturnsAnHeir[X]:
                return shapes.Ints | None

            type def ReturnsAFunction[X]:
                return (X) -> shapes.value

            type def Named[X]:
                shape = shapes.Row
                return list[shape]

            type def Applies[X]:
                return shapes.Runs["applied in a body"]

            def f(a: shapes.Runs["program"]): ...
            "#,
        ),
    ])?;

    assert_eq!(
        made_by_checking(&case, &["main.by", "shapes.by"])?,
        ["program"]
    );
    Ok(())
}

/// The files that checking `main.by` makes beside the `written` ones.
fn made_by_checking(case: &CliTest, written: &[&str]) -> anyhow::Result<Vec<String>> {
    let output = case
        .command()
        .arg("main.by")
        // a body runs in the `python3` of `PATH`
        .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
        .output()?;
    let mut made: Vec<_> = std::fs::read_dir(case.root())?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<_>>()?;
    made.retain(|name| !written.contains(&name.as_str()));
    made.sort();
    assert!(
        !output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(made)
}
