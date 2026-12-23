use ruff_python_ast::comparable::ComparableStmt;
use ruff_python_ast::helpers::{
    EXTENSION_DEF_MARKER, PROTOCOL_CLASS_MARKER, UseSiteVariance, use_site_variance_marker,
};
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::{Visitor, walk_body, walk_expr};
use ruff_python_ast::{
    self as ast, CallableParameterModifiers, CastKind, Expr, InterpolatedStringElement,
    IpyEscapeKind, ModModule, Number, Operator, ParameterBorrow, Pattern, Stmt, StmtFunctionDef,
    TypeParam, UnaryOp, is_destructure_binder,
};
use ruff_text_size::{Ranged, TextLen, TextRange, TextSize};

use crate::{
    InterpolatedStringErrorType, LexicalErrorType, Mode, ParseError, ParseErrorType, ParseOptions,
    Parsed, parse, parse_cells_unchecked, parse_expression, parse_module, parse_unchecked,
};

/// Parse a module in basedpython mode so tests for `.by`-only syntax don't
/// trigger the `error_if_not_basedpython` parse-error gates.
fn parse_basedpython_module(source: &str) -> Parsed<ModModule> {
    crate::Parser::new(
        source,
        ParseOptions::from(Mode::Module).with_basedpython(true),
    )
    .parse()
    .try_into_module()
    .unwrap()
    .into_result()
    .unwrap()
}

/// Like [`parse_basedpython_module`], but keeps the parse errors so tests can assert on them.
fn parse_basedpython_module_with_errors(source: &str) -> Parsed<ModModule> {
    crate::Parser::new(
        source,
        ParseOptions::from(Mode::Module).with_basedpython(true),
    )
    .parse()
    .try_into_module()
    .unwrap()
}

/// the identity spelling recorded for each operator of the single comparison in
/// `source`, parsed as basedpython
fn identity_spellings(source: &str) -> Vec<bool> {
    let parsed = parse_basedpython_module(source);
    let [Stmt::Expr(statement)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single expression statement: {source}");
    };
    let Expr::Compare(compare) = statement.value.as_ref() else {
        panic!("expected a comparison: {source}");
    };
    (0..compare.ops.len())
        .map(|index| compare.is_identity_operator(index))
        .collect()
}

#[test]
fn identity_operators_are_recorded_per_operator() {
    // the two spellings share a `CmpOp`, so the parser records which it saw —
    // and records nothing at all when the answer is "none of them"
    assert_eq!(identity_spellings("a === b"), vec![true]);
    assert_eq!(identity_spellings("a !== b"), vec![true]);
    assert_eq!(identity_spellings("a is b"), vec![false]);
    assert_eq!(identity_spellings("a == b"), vec![false]);
    // a spelling recorded for one operator does not shift the others
    assert_eq!(identity_spellings("a == b === c"), vec![false, true]);
    assert_eq!(identity_spellings("a === b == c"), vec![true, false]);
    assert_eq!(
        identity_spellings("a === b !== c === d"),
        vec![true, true, true]
    );
}

/// `===` and `!==` are basedpython's identity operators. python has no such
/// operator, so a `.py` file spelling one is a syntax error there, as every
/// other basedpython-only form is
#[test]
fn identity_operators_are_not_python() {
    for source in ["a === b\n", "a !== b\n", "a == b === c\n"] {
        let parsed = parse_module(source);
        let Err(error) = parsed else {
            panic!("expected a syntax error for {source:?}");
        };
        assert!(
            matches!(&error.error, ParseErrorType::BasedPythonOnly(message) if message.contains("is not valid in .py files")),
            "{source:?}: {error}"
        );
    }
    assert!(
        parse_basedpython_module_with_errors("a === b !== c\n")
            .errors()
            .is_empty()
    );
}

#[test]
fn a_type_test_may_not_be_chained() {
    // python chains `a is int is str` into `a is int and int is str`, whose
    // second half asks whether the class `int` has the type `str`
    let parsed = parse_basedpython_module_with_errors("a is int is str\n");
    let errors = parsed.errors();
    assert!(
        errors
            .iter()
            .any(|error| matches!(error.error, ParseErrorType::ChainedTypeTest)),
        "expected a chained-type-test error, got {errors:?}"
    );
    // the reported range covers the whole comparison, which is what has to change
    let error = errors
        .iter()
        .find(|error| matches!(error.error, ParseErrorType::ChainedTypeTest))
        .unwrap();
    assert_eq!(&"a is int is str\n"[error.location], "a is int is str");
}

#[test]
fn a_trailing_type_test_may_not_be_chained() {
    // python reads `x < 1 is int` as `x < 1 and 1 is int`, testing the operand the
    // two comparisons share
    for source in ["x < 1 is int\n", "a == b is not None\n", "a === b is int\n"] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| matches!(error.error, ParseErrorType::ChainedTypeTest)),
            "expected a chained-type-test error for {source:?}, got {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn a_parenthesized_type_test_is_not_chained() {
    // parentheses make a type test an operand of its own, and a chain of identity
    // comparisons is ordinary python
    for source in [
        "(a < b) is int\n",
        "a < (b is int)\n",
        "(a is int) == (b is int)\n",
        "a === b < c\n",
        "a is int and b < c\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().is_empty(),
            "expected {source:?} to parse, got {:?}",
            parsed.errors()
        );
    }
}

/// the single expression statement of `source`, parsed as basedpython
fn single_expression(source: &str) -> Expr {
    let parsed = parse_basedpython_module(source);
    let [Stmt::Expr(statement)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single expression statement: {source}");
    };
    *statement.value.clone()
}

/// how many optional markers wrap `expr`, and what they wrap
fn peel_optionals(expr: &Expr) -> (usize, &Expr) {
    let mut depth = 0;
    let mut inner = expr;
    while let Expr::UnaryOp(unary) = inner
        && unary.op == UnaryOp::Optional
    {
        depth += 1;
        inner = &unary.operand;
    }
    (depth, inner)
}

#[test]
fn a_type_tests_optional_marker_belongs_to_its_type() {
    // `?` binds looser than a comparison, which would make `x is int?` the
    // optional of a comparison. the type test's type takes the marker instead
    for (source, depth) in [
        ("x is int?\n", 1),
        ("x is not int?\n", 1),
        ("x is (A | B)?\n", 1),
        ("x is A | B?\n", 1),
        ("x is int??\n", 2),
    ] {
        let Expr::Compare(compare) = single_expression(source) else {
            panic!("expected a comparison: {source}");
        };
        let (found, inner) = peel_optionals(&compare.comparators()[0]);
        assert_eq!(found, depth, "{source}");
        assert!(!inner.is_unary_op_expr(), "{source}");
    }

    // the type goes on after the marker, as it would in an annotation
    let Expr::Compare(compare) = single_expression("x is str? | int\n") else {
        panic!("expected a comparison");
    };
    let Expr::BinOp(union) = &compare.comparators()[0] else {
        panic!("expected a union target");
    };
    assert_eq!(union.op, Operator::BitOr);
    assert_eq!(peel_optionals(&union.left).0, 1);
}

#[test]
fn a_type_tests_result_form_belongs_to_its_type() {
    // `?` followed by an error type is the result form, and a type test's type
    // takes it as it takes the optional marker
    for source in ["x is int ? str\n", "x is not int ? str | bytes\n"] {
        let Expr::Compare(compare) = single_expression(source) else {
            panic!("expected a comparison: {source}");
        };
        let Expr::BinOp(result) = &compare.comparators()[0] else {
            panic!("expected a result target: {source}");
        };
        assert_eq!(result.op, Operator::Result, "{source}");
        assert!(result.left.is_name_expr(), "{source}");
    }

    // an optional marker after the error type is over the whole result, as in an
    // annotation
    let Expr::Compare(compare) = single_expression("x is int ? str?\n") else {
        panic!("expected a comparison");
    };
    let (depth, inner) = peel_optionals(&compare.comparators()[0]);
    assert_eq!(depth, 1);
    assert!(matches!(inner, Expr::BinOp(result) if result.op == Operator::Result));

    // the error type ends where the type test's type would, so a boolean operator
    // after it still joins the whole type test
    let Expr::BoolOp(and) = single_expression("x is int ? str and y\n") else {
        panic!("expected a boolean operation");
    };
    assert!(and.values[0].is_compare_expr());
}

#[test]
fn only_a_type_test_takes_a_trailing_optional_marker() {
    // an identity comparison and an equality compare values, so the marker keeps
    // wrapping the whole comparison, as it always did
    for source in ["x === y?\n", "x == y?\n"] {
        let expr = single_expression(source);
        let (depth, inner) = peel_optionals(&expr);
        assert_eq!(depth, 1, "{source}");
        assert!(inner.is_compare_expr(), "{source}");
    }
    // a `??` with a right operand is none-coalescing, not a double optional
    let Expr::BinOp(coalesce) = single_expression("x is int ?? y\n") else {
        panic!("expected none-coalescing");
    };
    assert_eq!(coalesce.op, Operator::Coalesce);
    assert!(coalesce.left.is_compare_expr());
}

/// The keyword-argument names of the single call statement in `source`, each
/// with the way it was spelled.
fn keyword_names(source: &str) -> Vec<(String, ruff_python_ast::KeywordKey)> {
    let parsed = parse_basedpython_module(source);
    let [Stmt::Expr(statement)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single expression statement: {source}");
    };
    let Expr::Call(call) = statement.value.as_ref() else {
        panic!("expected a call: {source}");
    };
    call.arguments
        .keywords
        .iter()
        .map(|keyword| {
            let name = keyword
                .arg
                .as_ref()
                .unwrap_or_else(|| panic!("expected a named keyword argument: {source}"));
            (name.to_string(), keyword.key)
        })
        .collect()
}

#[test]
fn basedpython_flexible_keyword_names() {
    use ruff_python_ast::KeywordKey::{Bare, Quoted};

    // a dotted path names itself; a string literal names its value, which the
    // spelling has to be remembered for so it can be written back
    assert_eq!(
        keyword_names("f(plain=1, foo.bar.baz=2, \"content-type\"=3)"),
        [
            ("plain".to_string(), Bare),
            ("foo.bar.baz".to_string(), Bare),
            ("content-type".to_string(), Quoted),
        ]
    );

    // the string's *value* is the name, so escapes are decoded and a raw
    // string's are not
    assert_eq!(
        keyword_names("f(\"a\\nb\"=1, r\"a\\nb\"=2, \"\"=3)"),
        [
            ("a\nb".to_string(), Quoted),
            ("a\\nb".to_string(), Quoted),
            (String::new(), Quoted),
        ]
    );
}

#[test]
fn basedpython_flexible_keyword_names_are_by_only() {
    // `.py` gets a message about the feature rather than the generic "Expected
    // a parameter name" it would report for any other expression
    for source in ["f(foo.bar=1)", "f(\"a b\"=1)"] {
        let parsed = parse_module(source).unwrap_err();
        assert!(
            parsed.to_string().contains("is not valid in `.py` files"),
            "{source}: {parsed}"
        );
    }
}

#[test]
fn basedpython_keyword_names_that_are_not_flexible_keys() {
    // an f-string, a bytes literal and an implicit concatenation each have no
    // one obvious name, and anything that has to be evaluated is not a name at
    // all — all of them stay the pre-existing error
    for source in [
        "f(f\"a\"=1)",
        "f(b\"a\"=1)",
        "f(\"a\" \"b\"=1)",
        "f(a[0]=1)",
        "f(g().b=1)",
        "f(a?.b=1)",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| error.to_string().contains("Expected a parameter name")),
            "{source}: {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_flexible_keyword_name_may_not_span_lines() {
    // the name is re-rendered from its source span, and a slice spanning lines
    // is not something the formatter can lay out
    let parsed = parse_basedpython_module_with_errors("f(foo.\n    bar=1)");
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.to_string().contains("may not span lines")),
        "{:?}",
        parsed.errors()
    );
}

#[test]
fn yield_recovery_reports_errors_in_source_order() {
    let source = "def f():\n    yield if flag\n";
    let parsed = parse_unchecked(source, ParseOptions::from(Mode::Module));

    assert!(
        matches!(
            parsed.errors(),
            [
                ParseError {
                    error: ParseErrorType::UnparenthesizedYieldExpression,
                    location: yield_range,
                },
                ParseError {
                    error: ParseErrorType::ExpectedToken {
                        expected: TokenKind::Else,
                        ..
                    },
                    location: else_range,
                },
            ] if yield_range.start() < else_range.start()
        ),
        "{:?}",
        parsed.errors()
    );
}

#[test]
fn test_modes() {
    let source = "a[0][1][2][3][4]";

    assert!(parse(source, ParseOptions::from(Mode::Expression)).is_ok());
    assert!(parse(source, ParseOptions::from(Mode::Module)).is_ok());
}

#[test]
fn basedpython_let_keyword_never_panics() {
    // `let` is only the declaration keyword when shaped like `let NAME =` or
    // `let NAME :`. anything else is an ordinary identifier and must parse
    // without panicking — regression for a `bump(Equal)` assertion that fired
    // when ERA001 parsed a comment such as `# the OS will let us`
    for source in [
        "let us",
        "let",
        "let = 5",
        "let(x)",
        "x = let + 1",
        "for let in items:\n    pass",
        "let x = 5",
        "let x: int = 5",
        "let x: int",
    ] {
        // success here is simply not panicking
        let _ = parse(
            source,
            ParseOptions::from(Mode::Module).with_basedpython(true),
        );
    }
}

#[test]
fn basedpython_declares_a_soft_keyword_name() {
    // a soft keyword is a keyword only where it introduces its own construct, so
    // everywhere else it names things like any identifier. typeshed has fields
    // called `type` (`socket.SocketType.type`, `asyncio.TransportSocket.type`),
    // and every declaration form has to accept one
    for source in [
        "let type: int",
        "let match = 1",
        "var case: bytes = b\"\"",
        "final type: int",
        "private match: str",
        "override type: int = 1",
        "sentinel type",
        "context match = 1",
    ] {
        let parsed = parse_basedpython_module(source);
        assert_eq!(parsed.syntax().body.len(), 1, "{source}");
    }

    // the one construct `type` does introduce still wins on its own shape
    let parsed = parse_basedpython_module("private type Alias = int\n");
    let [ruff_python_ast::Stmt::TypeAlias(alias)] = parsed.syntax().body.as_slice() else {
        panic!("expected a type alias");
    };
    assert!(alias.is_private);
}

/// the name a declaration introduced by a keyword declares: a class or a newtype
fn introduced_name(stmt: &Stmt) -> &str {
    match stmt {
        Stmt::ClassDef(class) => class.name.as_str(),
        Stmt::AnnAssign(assign) => match assign.target.as_ref() {
            Expr::Name(name) => name.id.as_str(),
            other => panic!("expected a name target, got {other:?}"),
        },
        other => panic!("expected a declaration, got {other:?}"),
    }
}

/// the interface at `index` in the `implements` declaration that is the whole body of
/// the one class in `parsed`
fn implemented_interface(parsed: &Parsed<ModModule>, index: usize) -> &str {
    let [Stmt::ClassDef(class)] = parsed.suite().as_slice() else {
        panic!("expected one class, got {:?}", parsed.suite());
    };
    let [Stmt::Expr(statement)] = class.body.as_slice() else {
        panic!(
            "expected one `implements` declaration, got {:?}",
            class.body
        );
    };
    let Expr::Call(call) = statement.value.as_ref() else {
        panic!(
            "expected an `implements` marker call, got {:?}",
            statement.value
        );
    };
    match call.arguments.args.get(index) {
        Some(Expr::Name(name)) => name.id.as_str(),
        other => panic!("expected an interface name at {index}, got {other:?}"),
    }
}

#[test]
fn basedpython_an_introducer_declares_a_soft_keyword_name() {
    // a soft keyword after `protocol`, `extension`, `newtype`, `implements` or
    // `enum class` is the name the declaration introduces
    for keyword in ["match", "case", "type", "lazy", "cast"] {
        for source in [
            format!("protocol {keyword}:\n    x: int\n"),
            format!("private protocol {keyword}:\n    x: int\n"),
            format!("@runtime_checkable\nprotocol {keyword}:\n    x: int\n"),
            format!("@runtime_checkable\nprivate protocol {keyword}:\n    x: int\n"),
            format!("extension {keyword}:\n    def f(self) -> int: ...\n"),
            format!("newtype {keyword} = int\n"),
            format!("enum class {keyword}:\n    case A\n"),
            format!("private enum class {keyword}:\n    case A\n"),
        ] {
            let parsed = parse_basedpython_module_with_errors(&source);
            assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
            let [stmt] = parsed.suite().as_slice() else {
                panic!("expected one statement for `{source}`");
            };
            assert_eq!(introduced_name(stmt), keyword, "{source}");
        }

        for (source, index) in [
            (format!("class A:\n    implements {keyword}, B\n"), 0),
            (format!("class A:\n    implements B, {keyword}\n"), 1),
        ] {
            let parsed = parse_basedpython_module_with_errors(&source);
            assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
            assert_eq!(implemented_interface(&parsed, index), keyword, "{source}");
        }
    }

    // a bare `enum E:` is reported as one error, whatever names the enum
    for keyword in ["match", "type", "cast"] {
        let source = format!("enum {keyword}:\n    case A\n");
        let parsed = parse_basedpython_module_with_errors(&source);
        let errors: Vec<String> = parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect();
        assert_eq!(
            errors,
            ["based enums must be written `enum class E:`, not `enum E:`"],
            "{source}"
        );
        assert_eq!(introduced_name(&parsed.suite()[0]), keyword, "{source}");
    }

    // `cast` followed by a type is the infix cast operator, so the keyword in front of it
    // is the value being cast rather than a declaration of something named `cast`
    for keyword in ["protocol", "extension", "implements", "enum"] {
        for operator in ["cast", "cast!", "cast?"] {
            let source = format!("{keyword} {operator} int\n");
            let parsed = parse_basedpython_module_with_errors(&source);
            assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
            let [Stmt::Expr(statement)] = parsed.suite().as_slice() else {
                panic!("expected an expression statement for `{source}`");
            };
            let Expr::Call(call) = statement.value.as_ref() else {
                panic!("expected a cast for `{source}`");
            };
            assert!(call.cast_kind.is_some(), "{source}");
        }
    }

    // a decorated modifier chain decides that it ends at a protocol by the same test, so
    // a cast there is reported as a decorator on something that is not a definition
    let parsed = parse_basedpython_module_with_errors("@d\nprivate protocol cast int\n");
    assert!(
        parsed.errors().iter().any(|error| error
            .error
            .to_string()
            .contains("Expected a definition or a binding after decorator")),
        "got {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_context_composes_with_the_declaration_modifiers() {
    // `context` takes its place in the modifier chain rather than forming a statement of
    // its own, so the declaration under it is whatever the other keywords make it and the
    // `context` rides along as a flag on the statement
    for source in [
        "context s = 1",
        "context s: int = 1",
        "context let s: int = 1",
        "context var s: int = 1",
        "private context let s = 1",
        "context private let s = 1",
    ] {
        let parsed = parse_basedpython_module(source);
        let [ruff_python_ast::Stmt::AnnAssign(decl)] = parsed.syntax().body.as_slice() else {
            panic!("expected one annotated assignment for `{source}`");
        };
        assert!(decl.is_context, "{source}");
    }

    // a variable that merely happens to be called `context` is untouched
    for source in ["context = 1", "context: int = 1"] {
        let parsed = parse_basedpython_module(source);
        if let [ruff_python_ast::Stmt::AnnAssign(decl)] = parsed.syntax().body.as_slice() {
            assert!(!decl.is_context, "{source}");
        }
        assert!(
            parsed.errors().is_empty(),
            "{source}: {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_context_is_not_a_definition_modifier() {
    // a `def` declares no variable for a call site to read, so `context` decides nothing
    // there and is reported rather than dropped
    let parsed = parse_basedpython_module_with_errors("context def f(): ...\n");
    assert!(
        parsed.errors().iter().any(|error| error
            .to_string()
            .contains("`context` is not a modifier on a `def` or a `class`")),
        "unexpected errors: {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_valueless_typed_let_parses_cleanly() {
    // `let x: T` with no initializer is a read-only declaration; it must parse
    // without error and produce an `AnnAssign` with no value
    let parsed = parse(
        "let x: int",
        ParseOptions::from(Mode::Module).with_basedpython(true),
    )
    .expect("valueless typed `let` should parse");
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
    let ruff_python_ast::Mod::Module(module) = parsed.syntax() else {
        panic!("expected a module");
    };
    let [ruff_python_ast::Stmt::AnnAssign(assign)] = module.body.as_slice() else {
        panic!("expected a single AnnAssign statement");
    };
    assert!(assign.value.is_none(), "valueless `let` must have no value");
}

#[test]
fn basedpython_valueless_untyped_let_parses_cleanly() {
    // a bare `let x` with neither type nor initializer is an uninitialized
    // declaration; it must parse without error and produce an `AnnAssign` with
    // no value (the `__let__` marker as a bare annotation)
    let parsed = parse(
        "let x\nx = 1\n",
        ParseOptions::from(Mode::Module).with_basedpython(true),
    )
    .expect("valueless untyped `let` should parse");
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
    let ruff_python_ast::Mod::Module(module) = parsed.syntax() else {
        panic!("expected a module");
    };
    let [ruff_python_ast::Stmt::AnnAssign(assign), _] = module.body.as_slice() else {
        panic!("expected an AnnAssign followed by an assignment");
    };
    assert!(assign.value.is_none(), "valueless `let` must have no value");
}

#[test]
fn basedpython_var_declaration_shapes() {
    // `var NAME = v` and `var NAME: T [= v]` are mutable declarations: the
    // keyword is carried by a synthetic marker annotation and the statement
    // means exactly `NAME [: T] = v`
    for (source, has_value) in [
        ("var x = 5", true),
        ("var x: int = 5", true),
        ("var x: int", false),
        ("private var x = 5", true),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single AnnAssign for `{source}`");
        };
        assert_eq!(
            assign.value.is_some(),
            has_value,
            "wrong initializer for `{source}`"
        );
        let Expr::Name(target) = assign.target.as_ref() else {
            panic!("expected a name target for `{source}`");
        };
        assert_eq!(target.id.as_str(), "x");
    }
}

#[test]
fn basedpython_bare_var_is_rejected() {
    // unlike `let x` (an uninitialized `Final`), `var x` declares nothing —
    // neither a type nor a value — so it is a parse error rather than a
    // statement that lowers to nothing
    let error = parse(
        "var x\n",
        ParseOptions::from(Mode::Module).with_basedpython(true),
    )
    .expect_err("bare `var` must be rejected");
    assert!(
        matches!(
            &error.error,
            ParseErrorType::OtherError(message)
                if message == "`var` declaration requires a type or an initializer"
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn basedpython_var_keyword_never_panics() {
    // as with `let`, `var` is only the declaration keyword in the declaration
    // shapes; every other use is an ordinary identifier and must parse
    for source in [
        "var",
        "var = 5",
        "var: int = 5",
        "var(x)",
        "x = var + 1",
        "var, y = 1, 2",
        "for var in items:\n    pass",
        "var x = 5",
        "var x: int = 5",
    ] {
        // success here is simply not panicking
        let _ = parse(
            source,
            ParseOptions::from(Mode::Module).with_basedpython(true),
        );
    }
}

#[test]
fn basedpython_var_as_identifier_is_not_a_declaration() {
    // `var = 5` binds a variable named `var`; the declaration path must not
    // claim it
    let parsed = parse_basedpython_module("var = 5\n");
    let [Stmt::Assign(assign)] = parsed.syntax().body.as_slice() else {
        panic!("expected a plain assignment");
    };
    let [Expr::Name(target)] = assign.targets.as_slice() else {
        panic!("expected a single name target");
    };
    assert_eq!(target.id.as_str(), "var");
}

#[test]
fn basedpython_local_once_param_modifiers() {
    // `local` / `once` before a parameter name are lifetime modifiers that the
    // parser consumes (no AST field). the parameter keeps its real name, and the
    // two may combine in either order (`once local fn`)
    for (source, param_name) in [
        ("def f(local x): ...", "x"),
        ("def f(once fn): ...", "fn"),
        ("def f(local x: int): ...", "x"),
        ("def f(once fn: int): ...", "fn"),
        ("def f(once local fn): ...", "fn"),
        ("def f(local once fn): ...", "fn"),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::FunctionDef(func)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single FunctionDef for `{source}`");
        };
        let param = func.parameters.args.first().expect("one positional param");
        assert_eq!(
            param.parameter.name.as_str(),
            param_name,
            "modifier keywords must be stripped from the name in `{source}`"
        );
    }
}

#[test]
fn basedpython_local_once_as_bare_param_name() {
    // a parameter literally named `local` or `once` (not followed by another
    // name) is an ordinary parameter — the trailing-`Name` guard keeps it from
    // being read as a modifier
    for (source, name) in [
        ("def f(local): ...", "local"),
        ("def f(once): ...", "once"),
        ("def f(local, once): ...", "local"),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::FunctionDef(func)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single FunctionDef for `{source}`");
        };
        assert_eq!(
            func.parameters.args[0].parameter.name.as_str(),
            name,
            "bare `{name}` must stay a parameter name in `{source}`"
        );
    }
}

/// the parameter names of the first function in `parsed`, which may be the first
/// statement of a class body
fn parameter_names(parsed: &Parsed<ModModule>) -> Vec<String> {
    let function = match parsed.suite().first() {
        Some(Stmt::FunctionDef(function)) => function,
        Some(Stmt::ClassDef(class)) => match class.body.first() {
            Some(Stmt::FunctionDef(function)) => function,
            other => panic!("expected a method, got {other:?}"),
        },
        other => panic!("expected a function or a class, got {other:?}"),
    };
    function
        .parameters
        .iter()
        .map(|parameter| parameter.name().to_string())
        .collect()
}

#[test]
fn basedpython_param_modifier_before_a_soft_keyword_name() {
    // a soft keyword lexes as its own token kind, but after a parameter modifier it
    // is the parameter's name like any other identifier
    for keyword in ["match", "case", "type", "lazy", "cast"] {
        for modifier in ["local", "once", "once local", "context", "context local"] {
            let source = format!("def f({modifier} {keyword}: int, {modifier} b: int): ...\n");
            let parsed = parse_basedpython_module_with_errors(&source);
            assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
            assert_eq!(parameter_names(&parsed), [keyword, "b"], "{source}");
        }
        for modifier in ["let", "var", "private let"] {
            let source = format!("class A:\n    init({modifier} {keyword}: int, var b: int = 1)\n");
            let parsed = parse_basedpython_module_with_errors(&source);
            assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
            assert_eq!(parameter_names(&parsed), ["self", keyword, "b"], "{source}");
        }
    }

    // a modifier keyword followed by a separator is the parameter itself, whether or
    // not a soft keyword names a parameter beside it
    for (source, names) in [
        ("def f(let, match): ...\n", &["let", "match"][..]),
        ("def f(local, type): ...\n", &["local", "type"]),
        ("def f(match, let): ...\n", &["match", "let"]),
        ("def f(local let): ...\n", &["let"]),
        (
            "def f(context: int, cast: int): ...\n",
            &["context", "cast"],
        ),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
        assert_eq!(parameter_names(&parsed), names, "{source}");
    }
}

#[test]
fn basedpython_local_once_param_rejected_in_py() {
    // the modifiers are `.by`-only; a `.py` file using them collects a
    // `BasedPythonOnly` gate error
    for source in ["def f(local x): ...", "def f(once fn): ..."] {
        let parsed = crate::Parser::new(source, ParseOptions::from(Mode::Module))
            .parse()
            .try_into_module()
            .expect("recovers to a module");
        assert!(
            parsed.errors().iter().any(ParseError::is_basedpython_only),
            "expected a BasedPythonOnly error for `{source}`, got {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_asserts_return_annotation() {
    // `-> asserts x` records the keyword on the function and keeps the asserted
    // expression as the annotation
    for (source, asserts) in [
        ("def f(x) -> asserts x: ...", true),
        ("def f(x) -> asserts not x: ...", true),
        ("def f(x) -> asserts x is int: ...", true),
        ("def f(x) -> asserts x is not None: ...", true),
        // a bare `asserts` is the ordinary type named `asserts`
        ("def f(x) -> asserts: ...", false),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::FunctionDef(func)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single FunctionDef for `{source}`");
        };
        assert_eq!(
            func.is_asserts_return, asserts,
            "unexpected assertion guard for `{source}`"
        );
        assert!(
            func.returns.is_some(),
            "the asserted expression is the annotation in `{source}`"
        );
    }
}

#[test]
fn basedpython_asserts_return_rejected_in_py() {
    // the keyword is `.by`-only; a `.py` file using it collects a
    // `BasedPythonOnly` gate error
    let source = "def f(x) -> asserts x: ...";
    let parsed = crate::Parser::new(source, ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("recovers to a module");
    assert!(
        parsed.errors().iter().any(ParseError::is_basedpython_only),
        "expected a BasedPythonOnly error for `{source}`, got {:?}",
        parsed.errors()
    );
}

/// the anonymous functions `parsed` holds, in source order, with the statement expression
/// each is the value of
fn anonymous_functions(parsed: &Parsed<ModModule>) -> Vec<(TextRange, StmtFunctionDef)> {
    struct Finder(Vec<(TextRange, StmtFunctionDef)>);
    impl Visitor<'_> for Finder {
        fn visit_expr(&mut self, expr: &Expr) {
            if let Expr::Statement(statement) = expr
                && let Some(function) = statement.anonymous_function()
            {
                self.0.push((statement.range, function.clone()));
            }
            walk_expr(self, expr);
        }
    }
    let mut finder = Finder(Vec::new());
    walk_body(&mut finder, &parsed.syntax().body);
    finder.0
}

#[test]
fn basedpython_anonymous_def_is_the_value_of_a_statement_expression() {
    for (source, is_async, is_generic) in [
        (
            "a = def (x: int) -> int:\n    print(x)\n    return x\n",
            false,
            false,
        ),
        ("let a = def (x: int) -> int:\n    return x\n", false, false),
        ("a: object = def () -> None:\n    pass\n", false, false),
        ("a = def (x: int) -> int: return x\n", false, false),
        ("a = async def () -> None:\n    pass\n", true, false),
        ("a = def [T](x: T) -> T:\n    return x\n", false, true),
        (
            "def f():\n    return def () -> int:\n        return 1\n",
            false,
            false,
        ),
        (
            "table = {}\ntable[0] = def () -> int:\n    return 0\n",
            false,
            false,
        ),
        // `def (` cannot start a named function, so on a line of its own it is an
        // anonymous one, which is how one is the value of a branch
        (
            "a = if c:\n    def (x: int) -> int:\n        return x\nelse:\n    None\n",
            false,
            false,
        ),
        (
            "a = if c:\n    async def () -> None:\n        pass\nelse:\n    None\n",
            true,
            false,
        ),
    ] {
        let parsed = parse_basedpython_module(source);
        let [(statement, function)] =
            anonymous_functions(&parsed)
                .try_into()
                .unwrap_or_else(|found: Vec<_>| {
                    panic!("expected one anonymous function in {source:?}, got {found:?}")
                });
        assert_eq!(function.is_async, is_async, "{source:?}");
        assert_eq!(function.type_params.is_some(), is_generic, "{source:?}");
        assert!(function.decorator_list.is_empty(), "{source:?}");
        assert!(!function.body.is_empty(), "{source:?}");
        assert_eq!(function.range, statement, "{source:?}");
        // the name is empty, just after the `def` keyword
        let def_end = TextSize::try_from(
            source[usize::from(function.range.start())..]
                .find("def")
                .unwrap()
                + "def".len(),
        )
        .unwrap()
            + function.range.start();
        assert_eq!(function.name.range, TextRange::empty(def_end), "{source:?}");
        assert!(function.name.is_empty(), "{source:?}");
    }
}

#[test]
fn basedpython_anonymous_def_ends_its_statement() {
    // the suite eats the statement's newline, so the next line is a statement of its own
    // rather than a continuation of the value
    let parsed =
        parse_basedpython_module("a = def () -> int:\n    return 1\nif True:\n    pass\n(b) = 1\n");
    assert_eq!(parsed.syntax().body.len(), 3);
}

#[test]
fn basedpython_anonymous_def_needs_a_body() {
    let parsed = parse_basedpython_module_with_errors("a = def (x: int) -> int\nb = 1\n");
    assert!(
        parsed.errors().iter().any(|error| matches!(
            error.error,
            ParseErrorType::ExpectedToken {
                expected: TokenKind::Colon,
                ..
            }
        )),
        "{:?}",
        parsed.errors()
    );
    assert_eq!(parsed.syntax().body.len(), 2);
}

#[test]
fn basedpython_anonymous_def_suite_must_be_the_whole_value() {
    for source in [
        "print(def () -> int:\n    return 1\n)\n",
        "a = 1 + def () -> int:\n    return 1\n",
        "a = 1; b = def () -> int:\n    return 1\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(!parsed.errors().is_empty(), "{source:?}");
        assert!(anonymous_functions(&parsed).is_empty(), "{source:?}");
    }
}

#[test]
fn basedpython_def_written_as_a_value_has_no_name() {
    let parsed =
        parse_basedpython_module_with_errors("a = def f(x: int) -> int:\n    return x\nb = 1\n");
    assert!(
        parsed.errors().iter().any(|error| matches!(
            &error.error,
            ParseErrorType::OtherError(message) if message.contains("has no name")
        )),
        "{:?}",
        parsed.errors()
    );
    assert_eq!(parsed.errors().len(), 1, "{:?}", parsed.errors());
    let [(_, function)] = anonymous_functions(&parsed)
        .try_into()
        .unwrap_or_else(|found: Vec<_>| panic!("expected one anonymous function, got {found:?}"));
    assert!(function.name.is_empty());
    assert_eq!(parsed.syntax().body.len(), 2);
}

#[test]
fn anonymous_def_is_not_python() {
    // in a `.py` file `def` never starts an expression, and `def (): ...` is a function
    // definition that is missing its name, as upstream recovers it
    let source = "a = def () -> int:\n    return 1\ndef (): ...\n";
    let parsed = crate::Parser::new(source, ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("recovers to a module");
    assert!(!parsed.errors().is_empty());
    assert!(anonymous_functions(&parsed).is_empty());
    assert!(parsed.syntax().body.iter().any(|stmt| matches!(
        stmt,
        Stmt::FunctionDef(function) if !function.is_anonymous
    )));
}

#[test]
fn anonymous_async_def_is_not_python() {
    // nor does `async`: `x = async def` and `async def ():` recover as they do upstream, and
    // `async for` and `async with` are untouched
    let source = "x = async def () -> int:\n    return 1\nasync def (): ...\n";
    let parsed = crate::Parser::new(source, ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("recovers to a module");
    assert!(!parsed.errors().is_empty());
    assert!(anonymous_functions(&parsed).is_empty());
}

#[test]
fn basedpython_async_statements_are_not_anonymous_functions() {
    let parsed = parse_basedpython_module(
        "async def f(xs):\n    async for x in xs:\n        pass\n    async with xs:\n        pass\n",
    );
    assert!(anonymous_functions(&parsed).is_empty());
}

#[test]
fn basedpython_anonymous_def_whose_value_is_unused() {
    // an anonymous `def` is a value, so one written as a statement that is not the value of a
    // statement expression's branch is a function whose name was left out
    let parsed = parse_basedpython_module_with_errors(
        "class C:\n    def (self) -> int:\n        return 1\n\ndef f(k: bool):\n    if k:\n        def (y: int) -> int:\n            return y\n    a = if k:\n        def (y: int) -> int:\n            return y\n    else:\n        None\n    return a\n",
    );
    let unused: Vec<_> = parsed
        .errors()
        .iter()
        .filter(|error| matches!(
            &error.error,
            ParseErrorType::OtherError(message) if message == "a `def` needs a name unless its value is used"
        ))
        .map(|error| error.location.start().to_u32())
        .collect();
    assert_eq!(unused, [13, 84], "{:?}", parsed.errors());
    assert_eq!(parsed.errors().len(), 2, "{:?}", parsed.errors());
}

#[test]
fn basedpython_decorated_def_needs_a_name() {
    let parsed =
        parse_basedpython_module_with_errors("@staticmethod\ndef (x: int) -> int:\n    return x\n");
    assert!(
        parsed.errors().iter().any(|error| matches!(
            &error.error,
            ParseErrorType::OtherError(message) if message == "a decorated `def` needs a name"
        )),
        "{:?}",
        parsed.errors()
    );
    assert_eq!(parsed.errors().len(), 1, "{:?}", parsed.errors());
}

#[test]
fn basedpython_local_once_in_callable_type() {
    // `local` / `once` modifiers inside a callable-type parameter list are
    // stripped from the element and recorded positionally against it, whichever
    // of the parameter-list shapes the list took: a lone parenthesized type, a
    // plain tuple, a parameter spec with separators, or named fields
    use ruff_python_ast::ParameterBorrow::{Local, None as NoBorrow, Once};
    for (source, expected) in [
        ("f: (local int) -> None", &[Local][..]),
        ("f: (once fn) -> None", &[Once]),
        // no modifier anywhere stays an empty slice rather than a run of `None`
        ("f: (int, str) -> None", &[]),
        ("f: (local list[int], once str) -> bool", &[Local, Once]),
        ("f: (int, local str) -> None", &[NoBorrow, Local]),
        (
            "f: (int, local str, /, once bool) -> None",
            &[NoBorrow, Local, Once],
        ),
        ("f: (local int, /, str) -> None", &[Local]),
        // named parameters carry the modifier before the name
        ("f: (local resource: Resource) -> None", &[Local]),
        ("f: (a: int, once cb: Callback) -> None", &[NoBorrow, Once]),
        // `once` implies the borrow, so it wins over a `local` written with it
        ("f: (once local fn) -> None", &[Once]),
        ("f: (local once fn) -> None", &[Once]),
        // an implicit receiver is not one of `args`, so the modifiers still
        // line up with the written parameters
        ("f: int.(local str) -> None", &[Local]),
        // a soft keyword after the modifier is the type it borrows
        ("f: (local type[int]) -> None", &[Local]),
        ("f: (int, once match) -> None", &[NoBorrow, Once]),
        ("f: (local cast) -> None", &[Local]),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single AnnAssign for `{source}`");
        };
        let Expr::CallableType(callable) = assign.annotation.as_ref() else {
            panic!("expected a callable type for `{source}`");
        };
        let borrows: Vec<_> = callable
            .callable_shape
            .as_ref()
            .map(|shape| {
                shape
                    .modifiers
                    .iter()
                    .map(|modifiers| modifiers.borrow)
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(borrows, expected, "recorded borrows for `{source}`");
        assert!(
            borrows.len() <= callable.args.len(),
            "borrows are recorded positionally, so they cannot outnumber the \
             parameters in `{source}`"
        );
    }
}

#[test]
fn basedpython_context_in_callable_type() {
    // `context` marks a callable-type parameter the way it marks a `def`'s, ahead
    // of any `local` / `once`, and is recorded positionally against it
    for (source, expected) in [
        ("f: (context level: str) -> None", &[true][..]),
        ("f: (int, context level: str) -> None", &[false, true]),
        ("f: (int, *, context level: str) -> None", &[false, true]),
        (
            "f: (a: int, context once cb: () -> None) -> None",
            &[false, true],
        ),
        ("f: (**P, context site: str) -> None", &[false, true]),
        // a type named `context` is a type, not a modifier
        ("f: (context) -> None", &[]),
        ("f: (int, context) -> None", &[]),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single AnnAssign for `{source}`");
        };
        let Expr::CallableType(callable) = assign.annotation.as_ref() else {
            panic!("expected a callable type for `{source}`");
        };
        let contexts: Vec<_> = callable
            .callable_shape
            .as_ref()
            .map(|shape| {
                shape
                    .modifiers
                    .iter()
                    .map(|modifiers| modifiers.is_context)
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(contexts, expected, "recorded contexts for `{source}`");
    }
}

#[test]
fn basedpython_context_placement_in_callable_type() {
    // a `context` parameter is filled by keyword, so a callable type places it
    // where a `def` may
    for (source, error) in [
        (
            "f: (context str) -> None",
            "a `context` parameter needs a name: its value is passed by keyword",
        ),
        (
            "f: (int, context level: str, /) -> None",
            "a positional-only parameter cannot be a `context` parameter",
        ),
        (
            "f: (context level: str, x: int) -> None",
            "parameter after a `context` parameter must also be `context`",
        ),
        (
            "f: (int, context level: str, *args: int) -> None",
            "`*` parameter cannot follow a `context` parameter",
        ),
        (
            "f: (context level: str, /) -> None",
            "a positional-only parameter cannot be a `context` parameter",
        ),
        (
            "f: (context *args: int) -> None",
            "a `*args` parameter cannot be a `context` parameter",
        ),
        (
            "f: (context **kwargs: int) -> None",
            "a `**kwargs` parameter cannot be a `context` parameter",
        ),
        (
            "f: (int, context level: str, **P) -> None",
            "a parameter pack cannot follow a `context` parameter: the positional arguments it \
             takes would fill it",
        ),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        let messages: Vec<_> = parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect();
        assert_eq!(messages, [error], "errors for `{source}`");
    }
    for source in [
        "f: (int, context level: str, *, x: int) -> None",
        "f: (int, context level: str, **kwargs: int) -> None",
        "f: (context level: str, once body: () -> None) -> None",
        "f: (int, /, context level: str) -> None",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
    }
}

#[test]
fn a_parameter_modifier_needs_a_parameter() {
    // only a callable type's parameter list and a parameter list given as a type argument
    // declare parameters
    for (source, error) in [
        (
            "a: (context a: int, b: str)\n",
            "`context` only modifies a parameter of a callable type or a `def`",
        ),
        (
            "a: (int, local b: str)\n",
            "`local` only modifies a parameter of a callable type or a `def`",
        ),
        (
            "print((context x))\n",
            "`context` only modifies a parameter of a callable type or a `def`",
        ),
        (
            "(context y) = 3\n",
            "`context` only modifies a parameter of a callable type or a `def`",
        ),
        (
            "z = (once q, r)\n",
            "`once` only modifies a parameter of a callable type or a `def`",
        ),
        (
            "a: W[(context a: int, b: str) | None]\n",
            "`context` only modifies a parameter of a callable type or a `def`",
        ),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        let messages: Vec<_> = parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect();
        assert_eq!(messages, [error], "errors for `{source}`");
    }
    for source in [
        "a: (context level: str) -> None\n",
        "a: W[(str, context level: str)]\n",
        "a: W[int, (local f: F,)]\n",
        "a: W[P=(context level: str,)]\n",
        "a: int.(context level: str) -> str\n",
        "a: [T](context x: T) -> T\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
    }
}

#[test]
fn a_type_parameter_bound_or_default_declares_parameters() {
    // a type parameter's bound and default may be a parameter list, which a `ParamSpec` is
    // bounded by or defaults to, as a type argument may
    for (source, expected) in [
        (
            "class W[P: (*: *, **: *) = (local a: int,)]: ...\n",
            CallableParameterModifiers {
                borrow: ParameterBorrow::Local,
                is_context: false,
            },
        ),
        (
            "type H[P: (*: *, **: *) = (context level: str,)] = (**P) -> None\n",
            CallableParameterModifiers {
                borrow: ParameterBorrow::None,
                is_context: true,
            },
        ),
        (
            "class W[P: (local a: int,)]: ...\n",
            CallableParameterModifiers {
                borrow: ParameterBorrow::Local,
                is_context: false,
            },
        ),
        (
            "def f[**P = (context level: str,)](): ...\n",
            CallableParameterModifiers {
                borrow: ParameterBorrow::None,
                is_context: true,
            },
        ),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
        let type_params = match parsed.suite().first() {
            Some(Stmt::ClassDef(class)) => class.type_params.as_deref(),
            Some(Stmt::TypeAlias(alias)) => alias.type_params.as_deref(),
            Some(Stmt::FunctionDef(function)) => function.type_params.as_deref(),
            _ => None,
        };
        let Some([type_param]) = type_params.map(|type_params| type_params.type_params.as_slice())
        else {
            panic!("expected one type parameter in {source:?}");
        };
        let list = match type_param {
            TypeParam::TypeVar(type_var) => {
                type_var.default.as_deref().or(type_var.bound.as_deref())
            }
            TypeParam::ParamSpec(param_spec) => param_spec.default.as_deref(),
            TypeParam::TypeVarTuple(_) => None,
        };
        let Some(Expr::Tuple(list)) = list else {
            panic!("expected a parameter list in {source:?}");
        };
        assert_eq!(
            list.parameter_modifiers(0),
            expected,
            "modifiers of `{source}`"
        );
    }
}

/// a `/` or `*` marker, or a variadic, may follow a named field of a parameter list
#[test]
fn a_parameter_marker_may_follow_a_named_field() {
    for (source, slash, star) in [
        ("a: (level: str, /) -> None\n", Some(1), None),
        ("a: (int, level: str, /) -> None\n", Some(2), None),
        ("a: (fn: F, *, name: str) -> None\n", None, Some(1)),
        ("a: (fn: F, *args: int) -> None\n", None, None),
        ("a: (fn: F, **kwargs: int) -> None\n", None, None),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
        let Some(Stmt::AnnAssign(assign)) = parsed.suite().first() else {
            panic!("expected an annotated assignment in {source:?}");
        };
        let Expr::CallableType(callable) = assign.annotation.as_ref() else {
            panic!("expected a callable type in {source:?}");
        };
        assert_eq!(callable.parameter_slash(), slash, "`/` of `{source}`");
        assert_eq!(callable.parameter_star(), star, "`*` of `{source}`");
    }
}

/// `cast` followed by a type is the infix cast operator, so the `local` written before it
/// is the value it casts rather than a modifier on a parameter named `cast`
#[test]
fn basedpython_local_before_an_infix_cast_is_its_operand() {
    for (source, kind) in [
        ("y = (local cast int)\n", CastKind::Static),
        ("y = (local cast! int)\n", CastKind::Checked),
        ("y = (local cast? int)\n", CastKind::Try),
        ("y = (local cast int, once)\n", CastKind::Static),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
        let [Stmt::Assign(assign)] = parsed.suite().as_slice() else {
            panic!("expected an assignment for `{source}`");
        };
        let call = match assign.value.as_ref() {
            Expr::Call(call) => call,
            Expr::Tuple(tuple) => match tuple.elts.first() {
                Some(Expr::Call(call)) => call,
                other => panic!("expected a cast first in `{source}`, got {other:?}"),
            },
            other => panic!("expected a cast in `{source}`, got {other:?}"),
        };
        assert_eq!(call.cast_kind, Some(kind), "{source}");
        let [_, Expr::Name(value)] = &*call.arguments.args else {
            panic!("expected the cast's value to be a name in `{source}`");
        };
        assert_eq!(value.id.as_str(), "local", "{source}");
    }
}

#[test]
fn basedpython_local_once_in_callable_type_rejected_in_py() {
    // the modifiers are `.by`-only here too
    let source = "f: (local int) -> None";
    let parsed = crate::Parser::new(source, ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("recovers to a module");
    assert!(
        parsed.errors().iter().any(ParseError::is_basedpython_only),
        "expected a BasedPythonOnly error for `{source}`, got {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_receiver_callable_type() {
    // `T.(...) -> R` records the receiver alongside the ordinary parameter list
    for (source, receiver, arg_count) in [
        ("f: int.() -> str", "int", 0usize),
        ("f: list[int].(str) -> bool", "list[int]", 1),
        ("f: int.(str, /, name: bytes) -> None", "int", 2),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single AnnAssign for `{source}`");
        };
        let Expr::CallableType(callable) = assign.annotation.as_ref() else {
            panic!("expected a callable type for `{source}`");
        };
        let spelled = callable
            .receiver
            .as_ref()
            .map(|receiver| &source[ruff_text_size::Ranged::range(receiver.as_ref())])
            .expect("the receiver should be recorded");
        assert_eq!(spelled, receiver, "receiver for `{source}`");
        assert_eq!(callable.args.len(), arg_count, "arg count for `{source}`");
    }
}

#[test]
fn basedpython_generic_callable_type() {
    // `[T](...) -> R` records the type parameters the callable binds ahead of its parameter list
    for (source, type_params, arg_count) in [
        ("f: [T](t: T) -> T", "[T]", 1usize),
        (
            "f: [T: int, *Ts, **P](T, /, name: str) -> T",
            "[T: int, *Ts, **P]",
            2,
        ),
        ("f: [T]() -> list[T]", "[T]", 0),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single AnnAssign for `{source}`");
        };
        let Expr::CallableType(callable) = assign.annotation.as_ref() else {
            panic!("expected a callable type for `{source}`");
        };
        let spelled = callable
            .type_params()
            .map(|type_params| &source[ruff_text_size::Ranged::range(type_params)])
            .expect("the type parameters should be recorded");
        assert_eq!(spelled, type_params, "type parameters for `{source}`");
        assert_eq!(callable.args.len(), arg_count, "arg count for `{source}`");
    }
}

#[test]
fn basedpython_generic_callable_type_binds_tighter_than_a_union() {
    // as `(a) -> int | None` is a callable or `None`, so is `[T](a: T) -> T | None`
    let parsed = parse_basedpython_module("f: [T](a: T) -> T | None");
    let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single AnnAssign");
    };
    let Expr::BinOp(union) = assign.annotation.as_ref() else {
        panic!("expected a union");
    };
    assert!(matches!(
        union.left.as_ref(),
        Expr::CallableType(callable) if callable.type_params().is_some()
    ));
}

#[test]
fn basedpython_generic_callable_type_in_a_return_type() {
    // the callable a function returns may be generic itself
    let source = "def f[A](a: A) -> [B](b: B) -> tuple[A, B]: ...";
    let parsed = parse_basedpython_module(source);
    let [Stmt::FunctionDef(function)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single function");
    };
    let Some(Expr::CallableType(callable)) = function.returns.as_deref() else {
        panic!("expected a callable return type");
    };
    assert!(callable.type_params().is_some());
}

#[test]
fn basedpython_list_type_argument_is_not_a_generic_callable_type() {
    // a `[` that no `(...) ->` follows is the list of a `Callable[[...], R]`, as before
    for source in [
        "f: Callable[[int], str]",
        "f: Callable[[T], T]",
        "f: Callable[[], None]",
    ] {
        let parsed = parse_basedpython_module(source);
        assert!(
            parsed.errors().is_empty(),
            "unexpected errors for `{source}`: {:?}",
            parsed.errors()
        );
        let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single AnnAssign for `{source}`");
        };
        assert!(
            assign.annotation.is_subscript_expr(),
            "expected a subscript for `{source}`"
        );
    }
}

#[test]
fn basedpython_callable_type_in_a_list_is_an_element() {
    // the `(...) ->` is an element of the list, not what follows a type-parameter list
    for (source, callables) in [
        ("f: Callable[[(int) -> str], str]", &[true][..]),
        ("f: Callable[[(...) -> int], str]", &[true]),
        ("f: Callable[[int, (int) -> str], str]", &[false, true]),
        (
            "f: Callable[[list[int], (int) -> str], str]",
            &[false, true],
        ),
        (
            "f: Callable[[(int) -> str, int], (int) -> str]",
            &[true, false],
        ),
        (
            "f: Callable[[\n    int,\n    (int) -> str,\n], str]",
            &[false, true],
        ),
        (
            "f: Callable[[[T](t: T) -> T, (int) -> str], str]",
            &[true, true],
        ),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single AnnAssign for `{source}`");
        };
        let Expr::Subscript(subscript) = assign.annotation.as_ref() else {
            panic!("expected a subscript for `{source}`");
        };
        let Expr::Tuple(arguments) = subscript.slice.as_ref() else {
            panic!("expected two type arguments for `{source}`");
        };
        let [Expr::List(parameters), _] = arguments.elts.as_slice() else {
            panic!("expected a parameter list for `{source}`");
        };
        let found: Vec<bool> = parameters
            .elts
            .iter()
            .map(Expr::is_callable_type_expr)
            .collect();
        assert_eq!(found, callables, "elements of `{source}`");
    }
}

#[test]
fn basedpython_generic_callable_type_is_not_parsed_in_py() {
    // python has no generic callable type, so the list is a list display there
    let parsed = crate::Parser::new("f: [T](t: T) -> T", ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("recovers to a module");
    assert!(!parsed.errors().is_empty(), "expected a syntax error");
    for stmt in parsed.syntax().body.as_slice() {
        if let Stmt::AnnAssign(assign) = stmt {
            assert!(
                !matches!(
                    assign.annotation.as_ref(),
                    Expr::CallableType(callable) if callable.type_params().is_some()
                ),
                "a python file parsed a generic callable type"
            );
        }
    }
}

#[test]
fn basedpython_receiver_callable_rejected_in_py() {
    // `.` followed by `(` is never valid python, so the form is `.by`-only
    let parsed = crate::Parser::new("f: int.() -> str", ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("recovers to a module");
    assert!(
        parsed.errors().iter().any(ParseError::is_basedpython_only),
        "expected a BasedPythonOnly error, got {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_local_in_callable_rejected_in_py() {
    // the modifier is `.by`-only inside a callable type too
    let parsed = crate::Parser::new("f: (local int) -> None", ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("recovers to a module");
    assert!(
        parsed.errors().iter().any(ParseError::is_basedpython_only),
        "expected a BasedPythonOnly error, got {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_decorated_protocol_keyword() {
    // a decorator before the `protocol` introducer (e.g. `@runtime_checkable
    // protocol P:`) must route through the protocol parser, carrying the
    // decorator, rather than erroring with "expected class after decorator"
    let parsed = parse(
        "@runtime_checkable\nprotocol P:\n    def m(self) -> int: ...\n",
        ParseOptions::from(Mode::Module).with_basedpython(true),
    )
    .expect("decorated `protocol` should parse");
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
    let ruff_python_ast::Mod::Module(module) = parsed.syntax() else {
        panic!("expected a module");
    };
    let [ruff_python_ast::Stmt::ClassDef(class)] = module.body.as_slice() else {
        panic!("expected a single ClassDef");
    };
    // the real decorator plus the synthetic `protocol_class` marker
    let names: Vec<&str> = class
        .decorator_list
        .iter()
        .filter_map(|d| d.expression.as_name_expr().map(|n| n.id.as_str()))
        .collect();
    assert_eq!(names, ["runtime_checkable", PROTOCOL_CLASS_MARKER]);
}

/// in a `.py` file a decorator over a modifier word that starts no definition gets python's
/// own recovery, as a decorator over any other statement does
#[test]
fn a_decorator_over_a_modifier_word_in_a_py_file_recovers() {
    for source in [
        "@d\nfinal x\n",
        "@d\nfinal = 1\n",
        "@d\nprivate x = 1\n",
        "@d\nprivate protocol cast int\n",
    ] {
        let parsed = crate::parse_unchecked(source, ParseOptions::from(Mode::Module));
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| error.error.to_string().starts_with(
                    "Expected class, function definition or async function definition"
                )),
            "{source}: {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_final_in_modifier_chain_keeps_final_marker() {
    // `final` combined with another modifier must still carry the `__final__`
    // marker (a `__final__[T]` subscript) so ty applies `Final`, rather than the
    // no-op `__modifier_annot__` that drops the qualifier
    let parsed = parse_basedpython_module("final override x: int\n");
    let [Stmt::AnnAssign(assign)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single AnnAssign");
    };
    let Expr::Subscript(sub) = assign.annotation.as_ref() else {
        panic!("expected a `__final__[T]` subscript annotation");
    };
    assert!(matches!(sub.value.as_ref(), Expr::Name(n) if n.id == "__final__"));
}

#[test]
fn basedpython_paramspec_arrow_params_parse() {
    // a bare `**P` in an arrow parameter list encodes as `Starred(Starred(Name))`
    // (a `ParamSpec`) — `(**P)` and the Concatenate `(T, **P)` both parse cleanly
    // rather than dropping `**P` or erroring
    for source in ["f: (**P) -> int\n", "g: (str, int, **P) -> bool\n"] {
        let parsed = parse(
            source,
            ParseOptions::from(Mode::Module).with_basedpython(true),
        )
        .expect("should parse");
        assert!(
            parsed.errors().is_empty(),
            "unexpected parse errors in {source:?}: {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_unpacked_variadic_arrow_params_parse() {
    // a starred element in an arrow parameter list unpacks a variadic type. the lone
    // `(*Ts)` group is the interesting one: `(*x)` is otherwise rejected, and the arrow
    // is only seen after the group has been parsed
    for source in [
        "f: (*Ts) -> int\n",
        "g: (int, *Ts) -> int\n",
        "h: (*args: *Ts) -> int\n",
    ] {
        let parsed = parse(
            source,
            ParseOptions::from(Mode::Module).with_basedpython(true),
        )
        .expect("should parse");
        assert!(
            parsed.errors().is_empty(),
            "unexpected parse errors in {source:?}: {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_lone_starred_group_without_arrow_still_errors() {
    let parsed = parse(
        "x = (*a)\n",
        ParseOptions::from(Mode::Module).with_basedpython(true),
    );
    assert!(
        parsed.is_err(),
        "a parenthesized starred expression is only valid as a callable's parameter list"
    );
}

#[test]
fn basedpython_build_parses_to_marked_class() {
    let parsed = parse_basedpython_module("build:\n    GIT_SHA: str\n");
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single ClassDef");
    };
    assert!(class.is_build_stamps());
    assert_eq!(class.name.as_str(), "build");
    // the name stands for no source identifier, so it spans nothing
    assert!(class.name.range().is_empty());
    let [marker] = class.decorator_list.as_slice() else {
        panic!("expected the one synthetic marker");
    };
    // the marker covers the keyword itself, which is what highlights it
    assert_eq!(
        &"build:\n    GIT_SHA: str\n"
            [usize::from(marker.range().start())..usize::from(marker.range().end())],
        "build"
    );
    assert!(matches!(
        class.body.as_slice(),
        [Stmt::AnnAssign(a)] if a.target.as_name_expr().is_some_and(|n| n.id == "GIT_SHA")
    ));
}

#[test]
fn basedpython_build_annotation_is_still_an_assignment() {
    // `build` is an ordinary name everywhere but in front of a block-opening
    // colon, so an annotated assignment that happens to use it still parses as one
    let parsed = parse_basedpython_module("build: int = 3\n");
    assert!(matches!(
        parsed.syntax().body.as_slice(),
        [Stmt::AnnAssign(_)]
    ));
}

#[test]
fn build_block_is_rejected_in_python() {
    let parsed = parse(
        "build:\n    GIT_SHA: str\n",
        ParseOptions::from(Mode::Module),
    );
    assert!(parsed.is_err(), "a `build` block is basedpython-only");
}

#[test]
fn basedpython_extension_parses_to_marked_class() {
    let parsed = parse_basedpython_module(
        "extension list:\n    def second(self) -> Element:\n        return self[1]\n",
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single ClassDef");
    };
    assert_eq!(class.name.as_str(), "list");
    assert!(class.type_params.is_none());
    assert!(class.arguments.is_none());
    let names: Vec<&str> = class
        .decorator_list
        .iter()
        .filter_map(|d| d.expression.as_name_expr().map(|n| n.id.as_str()))
        .collect();
    assert_eq!(names, [EXTENSION_DEF_MARKER]);
    assert!(matches!(class.body.as_slice(), [Stmt::FunctionDef(f)] if f.name.as_str() == "second"));
}

#[test]
fn basedpython_extension_with_bounds_parses_type_params() {
    let parsed = parse_basedpython_module(
        "extension list[Element: int]:\n    def total(self) -> int:\n        return sum(self)\n",
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single ClassDef");
    };
    let type_params = class.type_params.as_ref().expect("expected type params");
    assert_eq!(type_params.type_params.len(), 1);
    let param = type_params.type_params[0]
        .as_type_var()
        .expect("expected a plain TypeVar param");
    assert_eq!(param.name.as_str(), "Element");
    assert!(param.bound.is_some());
}

#[test]
fn basedpython_extension_conformances_parse_as_bases() {
    // the conformance list rides where a class's bases do, so the extension
    // literal derives the interfaces it declares conformance to
    let parsed = parse_basedpython_module(
        "extension list[Element: int](Show, Size):\n    override def show(self): ...\n",
    );
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single ClassDef");
    };
    assert_eq!(class.name.as_str(), "list");
    assert!(class.is_extension());
    assert!(class.type_params.is_some());
    let bases: Vec<&str> = class
        .bases()
        .iter()
        .filter_map(|base| base.as_name_expr().map(|name| name.id.as_str()))
        .collect();
    assert_eq!(bases, ["Show", "Size"]);
}

#[test]
fn basedpython_extension_conformance_list_rejects_keywords_and_unpacking() {
    // a conformance list names interfaces; a keyword has no meaning there, and
    // an unpacking cannot be resolved to the interfaces to register under
    for (source, expected) in [
        (
            "extension str(metaclass=type):\n    def f(self): ...\n",
            "not keyword arguments",
        ),
        (
            "extension str(*bases):\n    def f(self): ...\n",
            "cannot be unpacked",
        ),
    ] {
        let parsed = crate::Parser::new(
            source,
            ParseOptions::from(Mode::Module).with_basedpython(true),
        )
        .parse()
        .try_into_module()
        .unwrap();
        assert!(
            parsed
                .errors()
                .iter()
                .any(|e| e.to_string().contains(expected)),
            "expected {expected:?} for {source:?}, got: {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_extension_soft_keyword_stays_a_name() {
    // `extension` only introduces a declaration when followed by a name.
    // every other shape must remain an ordinary identifier
    for source in [
        "extension = 1",
        "extension(x)",
        "extension[0]",
        "print(extension)",
        "extension.field = 2",
        "extension: int = 3",
    ] {
        let parsed = parse_basedpython_module(source);
        assert!(
            parsed.errors().is_empty(),
            "unexpected parse errors in {source:?}: {:?}",
            parsed.errors()
        );
        assert!(
            !matches!(parsed.syntax().body.as_slice(), [Stmt::ClassDef(_)]),
            "{source:?} must not parse as an extension declaration"
        );
    }
}

#[test]
fn extension_rejected_in_py_file() {
    // the `extension` introducer is basedpython-only
    let has_error = match parse(
        "extension list:\n    def second(self): ...\n",
        ParseOptions::from(Mode::Module),
    ) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(has_error, "`extension` must be rejected in a .py file");
}

#[test]
fn final_annotation_rejected_in_py_file() {
    // `final x: T` is basedpython-only; a plain `.py` parse must report the gate
    let has_error = match parse("final x: int\n", ParseOptions::from(Mode::Module)) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(
        has_error,
        "`final` annotation must be rejected in a .py file"
    );
}

#[test]
fn decorated_protocol_rejected_in_py_file() {
    // the `protocol` introducer is basedpython-only
    let has_error = match parse(
        "@runtime_checkable\nprotocol P: ...\n",
        ParseOptions::from(Mode::Module),
    ) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(has_error, "`protocol` must be rejected in a .py file");
}

#[test]
fn test_expr_mode_invalid_syntax1() {
    let source = "first second";
    let error = parse_expression(source).unwrap_err();

    insta::assert_debug_snapshot!(error);
}

#[test]
fn test_expr_mode_invalid_syntax2() {
    let source = r"first

second
";
    let error = parse_expression(source).unwrap_err();

    insta::assert_debug_snapshot!(error);
}

#[test]
fn test_expr_mode_invalid_syntax3() {
    let source = r"first

second

third
";
    let error = parse_expression(source).unwrap_err();

    insta::assert_debug_snapshot!(error);
}

#[test]
fn test_expr_mode_valid_syntax() {
    let source = "first

";
    let parsed = parse_expression(source).unwrap();

    insta::assert_debug_snapshot!(parsed.expr());
}

#[test]
fn test_unicode_aliases() {
    // https://github.com/RustPython/RustPython/issues/4566
    let source = r#"x = "\N{BACKSPACE}another cool trick""#;
    let suite = parse_module(source).unwrap().into_suite();

    insta::assert_debug_snapshot!(suite);
}

#[test]
fn nfkc_normalizes_names() {
    let parsed = parse_expression("𝒞").unwrap();
    let Expr::Name(name) = parsed.expr() else {
        panic!("expected name expression, got {:?}", parsed.expr());
    };

    assert_eq!(name.id.as_str(), "C");
}

#[test]
fn nfkc_normalizes_dotted_names() {
    let suite = parse_module("import 𝒞.𝒟").unwrap().into_suite();
    let [Stmt::Import(import)] = suite.as_slice() else {
        panic!("expected a single import statement, got {suite:?}");
    };
    let [alias] = import.names.as_slice() else {
        panic!("expected a single import alias, got {:?}", import.names);
    };

    assert_eq!(alias.name.id.as_str(), "C.D");
}

#[test]
fn postfix_operations_clear_parenthesized_flag() {
    let is_parenthesized = |source| {
        let mut parser = super::Parser::new(source, ParseOptions::from(Mode::Expression));
        let parsed = parser.parse_conditional_expression_or_higher();
        parsed.is_parenthesized
    };

    assert!(!is_parenthesized("(x).attr"));
    assert!(!is_parenthesized("(x)[0]"));
    assert!(!is_parenthesized("(x)()"));
}

#[test]
fn number_values() {
    let cases = [
        ("1E400", Number::Float(f64::INFINITY)),
        (
            "1E400J",
            Number::Complex {
                real: 0.0,
                imag: f64::INFINITY,
            },
        ),
        (
            "123_456_789_123_456_789_123_456_789_123_456_789",
            Number::Int("123456789123456789123456789123456789".parse().unwrap()),
        ),
        (
            "000_123_456_789_123_456_789_123_456_789_123_456_789J",
            Number::Complex {
                real: 0.0,
                imag: 1.234_567_891_234_567_8e35,
            },
        ),
    ];

    for (source, expected) in cases {
        let parsed = parse_expression(source).unwrap();
        let Expr::NumberLiteral(number) = parsed.expr() else {
            panic!(
                "expected number expression for {source:?}, got {:?}",
                parsed.expr()
            );
        };

        assert_eq!(number.value, expected, "source: {source:?}");
    }
}

#[test]
fn malformed_radix_literals() {
    for source in ["0x", "0o", "0b", "0x_", "0x__1"] {
        assert!(parse_expression(source).is_err(), "source: {source:?}");
    }
}

#[test]
fn interpolated_string_escaped_brace_values() {
    let cases = [
        (r"f'\{{1}}'", r"\{1}"),
        (r"f'\}}'", r"\}"),
        (r"f'\\{{1}}'", r"\{1}"),
        (r"f'\\\{{1}}'", r"\\{1}"),
        (r"t'\{{1}}'", r"\{1}"),
        (r"t'\}}'", r"\}"),
        (r"t'\\{{1}}'", r"\{1}"),
        (r"t'\\\{{1}}'", r"\\{1}"),
        (r"rf'\{{1}}'", r"\{1}"),
        (r"rt'\{{1}}'", r"\{1}"),
    ];

    for (source, expected) in cases {
        let parsed = parse_expression(source).unwrap();
        let elements = match parsed.expr() {
            Expr::FString(string) => &string.as_single_part_fstring().unwrap().elements,
            Expr::TString(string) => &string.as_single_part_tstring().unwrap().elements,
            expression => panic!("expected interpolated string for {source:?}, got {expression:?}"),
        };
        let [InterpolatedStringElement::Literal(literal)] = &**elements else {
            panic!("expected one literal element for {source:?}");
        };

        assert_eq!(&*literal.value, expected, "source: {source:?}");
    }
}

#[test]
fn ipython_escape_command_values() {
    let cases = [
        ("?foo?", IpyEscapeKind::Help, "foo"),
        ("??   foo?", IpyEscapeKind::Help, "foo"),
        ("??   foo  ?", IpyEscapeKind::Help2, "   foo  ?"),
        ("?foo??", IpyEscapeKind::Help2, "foo"),
        ("%foo?", IpyEscapeKind::Help, "%foo"),
        ("%foo??", IpyEscapeKind::Help2, "%foo"),
        ("%%foo???", IpyEscapeKind::Magic2, "foo???"),
        ("!pwd?", IpyEscapeKind::Shell, "pwd?"),
        ("?? \\\n    foo?", IpyEscapeKind::Help, "foo"),
        ("?? \\\r    foo?", IpyEscapeKind::Help, "foo"),
        ("?? \\\r\n    foo?", IpyEscapeKind::Help, "foo"),
    ];

    for (source, expected_kind, expected_value) in cases {
        let suite = parse(source, ParseOptions::from(Mode::Ipython))
            .unwrap()
            .try_into_module()
            .unwrap()
            .into_suite();
        let [Stmt::IpyEscapeCommand(command)] = suite.as_slice() else {
            panic!("expected one IPython escape command for {source:?}, got {suite:?}");
        };

        assert_eq!(command.kind, expected_kind, "source: {source:?}");
        assert_eq!(&*command.value, expected_value, "source: {source:?}");
    }
}

#[test]
fn ipython_escape_command_expression_values() {
    let cases = [
        ("x = !!foo", IpyEscapeKind::Shell, "!foo"),
        ("x = %%foo", IpyEscapeKind::Magic, "%foo"),
    ];

    for (source, expected_kind, expected_value) in cases {
        let suite = parse(source, ParseOptions::from(Mode::Ipython))
            .unwrap()
            .try_into_module()
            .unwrap()
            .into_suite();
        let [Stmt::Assign(assign)] = suite.as_slice() else {
            panic!("expected one assignment for {source:?}, got {suite:?}");
        };
        let Expr::IpyEscapeCommand(command) = assign.value.as_ref() else {
            panic!(
                "expected an IPython escape command for {source:?}, got {:?}",
                assign.value
            );
        };

        assert_eq!(command.kind, expected_kind, "source: {source:?}");
        assert_eq!(&*command.value, expected_value, "source: {source:?}");
    }
}

#[test]
fn test_ipython_escape_commands() {
    let parsed = parse(
        r"
# Normal Python code
(
    a
    %
    b
)

# Dynamic object info
??a.foo
?a.foo
?a.foo?
??a.foo()??

# Line magic
%timeit a = b
%timeit foo(b) % 3
%alias showPath pwd && ls -a
%timeit a =\
  foo(b); b = 2
%matplotlib --inline
%matplotlib \
    --inline

# System shell access
!pwd && ls -a | sed 's/^/\    /'
!pwd \
  && ls -a | sed 's/^/\\    /'
!!cd /Users/foo/Library/Application\ Support/

# Let's add some Python code to make sure that earlier escapes were handled
# correctly and that we didn't consume any of the following code as a result
# of the escapes.
def foo():
    return (
        a
        !=
        b
    )

# Transforms into `foo(..)`
/foo 1 2
;foo 1 2
,foo 1 2

# Indented escape commands
for a in range(5):
    !ls

p1 = !pwd
p2: str = !pwd
foo = %foo \
    bar
bar = %foo?
baz = !pwd?

% foo
foo = %foo  # comment

# Help end line magics
foo?
foo.bar??
foo.bar.baz?
foo[0]??
foo[0][1]?
foo.bar[0].baz[1]??
foo.bar[0].baz[2].egg??
"
        .trim(),
        ParseOptions::from(Mode::Ipython),
    )
    .unwrap();
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn re_lexing_preserves_implicit_parentheses() {
    let source = "f\"{x\n";
    let parsed = parse_unchecked(source, ParseOptions::from(Mode::ParenthesizedExpression));

    // At EOF the lexer has already popped the f-string and restored the initial nesting
    // level. Re-lexing the newline would discard the missing-quote error.
    assert!(
        parsed
            .tokens()
            .iter()
            .any(|token| token.kind() == TokenKind::NonLogicalNewline)
    );
    assert_eq!(
        parsed.errors(),
        [ParseError {
            error: ParseErrorType::Lexical(LexicalErrorType::FStringError(
                InterpolatedStringErrorType::UnterminatedString,
            )),
            location: TextRange::empty(source.text_len()),
        }]
    );
}

#[test]
fn re_lexing_discards_stale_string_errors() {
    // Let the parser trigger re-lexing, then inspect the lexer errors before the merge.
    let lex_errors = |source: &str| {
        let mut parser = super::Parser::new(source, ParseOptions::from(Mode::Module));
        parser.parse_module();
        let (_, errors) = parser.tokens.finish();
        errors
    };

    // After recovery, `'abc` is part of the triple-quoted f-string.
    let source = r#"f"""{x
'abc
""""#;
    insta::assert_debug_snapshot!(lex_errors(source), @"[]");

    // Here the f-string ends at the newline. The lexer sees `'abc` twice
    // but should only report the unclosed string once.
    let source = r#"f"{x
'abc"#;
    insta::assert_debug_snapshot!(lex_errors(source), @"
    [
        LexicalError {
            error: FStringError(
                UnterminatedString,
            ),
            location: 4..4,
        },
        LexicalError {
            error: UnclosedStringError,
            location: 5..9,
        },
    ]
    ");
}

#[test]
fn test_fstring_expr_inner_line_continuation_and_t_string() {
    let source = r#"f'{\t"i}'"#;

    let parsed = parse_expression(source);

    let error = parsed.unwrap_err();

    insta::assert_debug_snapshot!(error);
}

#[test]
fn test_fstring_expr_inner_line_continuation_newline_t_string() {
    let source = r#"f'{\
t"i}'"#;

    let parsed = parse_expression(source);

    let error = parsed.unwrap_err();

    insta::assert_debug_snapshot!(error);
}

#[test]
fn test_tstring_fstring_middle() {
    let source = "t'{:{F'{\0}F";
    let parsed = parse_expression(source);

    let error = parsed.unwrap_err();

    insta::assert_debug_snapshot!(error);
}

#[test]
fn test_tstring_fstring_middle_fuzzer() {
    let source = "A1[A\u{c}\0:+,>1t'{:f\0:{f\"f\0:\0{fm\0:{f:\u{10}\0\0\0:bb\0{@f>f\u{1}'\0f";
    let parsed = parse_expression(source);

    let error = parsed.unwrap_err();

    insta::assert_debug_snapshot!(error);
}

#[test]
fn test_anon_named_tuple_alias() {
    let source = "a = (name: str, age: int)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_decorated_modifier_method() {
    // `@overload class def open(...)` (a real decorator before a `class def` /
    // `static def` modifier) must parse — the real decorator is kept and the
    // modifier becomes a synthetic decorator, so each method carries two. this
    // is the `tarfile.open` shape that previously failed to parse.
    let parsed = parse_basedpython_module(
        "\
class C:
    @overload
    class def open(cls, x: int) -> int: ...
    @overload
    static def make(x: str) -> str: ...
",
    );
    let Some(Stmt::ClassDef(class)) = parsed.syntax().body.first() else {
        panic!("expected a class definition");
    };
    let methods: Vec<_> = class
        .body
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(func) => Some(func),
            _ => None,
        })
        .collect();
    assert_eq!(methods.len(), 2);
    for method in methods {
        // `@overload` plus the synthetic modifier decorator (`classmethod` /
        // `static`)
        assert_eq!(method.decorator_list.len(), 2);
    }
}

#[test]
fn test_modifier_before_classmethod() {
    // a modifier keyword before the `class def` classmethod modifier — e.g.
    // `override class def __prepare__(...)`. the leading `class` must be
    // recognised as the classmethod modifier, not as a class definition (which
    // would parse `def` as the class name and drop the method)
    let parsed = parse_basedpython_module(
        "\
class C:
    override class def f(cls) -> int: ...
    final class def g(cls) -> int: ...
",
    );
    let Some(Stmt::ClassDef(class)) = parsed.syntax().body.first() else {
        panic!("expected a class definition");
    };
    let methods: Vec<_> = class
        .body
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(func) => Some(func),
            _ => None,
        })
        .collect();
    assert_eq!(
        methods.len(),
        2,
        "both classmethods must parse as functions"
    );
    assert_eq!(methods[0].name.as_str(), "f");
    assert_eq!(methods[1].name.as_str(), "g");
    for method in methods {
        // the outer modifier (`override` / `final`) plus the synthetic
        // `classmethod` decorator
        assert_eq!(method.decorator_list.len(), 2);
    }
}

/// `frozen` qualifies `data`, so it consumes a second keyword only when that
/// keyword is `data`. consuming whatever followed swallowed a neighbouring
/// modifier — `frozen final class` silently lost its `final` — and asserted on a
/// chain that had no second keyword at all
#[test]
fn basedpython_frozen_needs_its_data() {
    for source in [
        "frozen def f(): ...\n",
        "frozen class A: ...\n",
        "frozen async def f(): ...\n",
        "frozen final class A: ...\n",
        "frozen protocol P: ...\n",
        "class A:\n    frozen def m(self): ...\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().iter().any(|error| error
                .to_string()
                .contains("`frozen` qualifies `data class`")),
            "expected the `frozen` error for `{source}`, got {:?}",
            parsed.errors()
        );
    }
}

/// `frozen data`, and the chains around it, still parse cleanly
#[test]
fn basedpython_frozen_data_still_parses() {
    for source in [
        "frozen data class A:\n    x: int\n",
        "final frozen data class A:\n    x: int\n",
        "open frozen data class A:\n    x: int\n",
        "private frozen data class A:\n    x: int\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            parsed.errors()
        );
    }
}

/// a modifier that reads on one definition kind decides nothing on the other.
/// it used to parse clean and be carried into a lowering with no arm for it,
/// which left the keyword in the emitted python
#[test]
fn basedpython_a_modifier_names_its_definition_kind() {
    for (source, expected) in [
        (
            "sealed def f(): ...\n",
            "`sealed` is not a modifier on a `def`",
        ),
        (
            "class A:\n    sealed def m(self): ...\n",
            "`sealed` is not a modifier on a `def`",
        ),
        ("data def f(): ...\n", "`data` is not a modifier on a `def`"),
        (
            "frozen data def f(): ...\n",
            "`frozen data` is not a modifier on a `def`",
        ),
        (
            "override class A: ...\n",
            "`override` is not a modifier on a `class`",
        ),
        (
            "static class A: ...\n",
            "`static` is not a modifier on a `class`",
        ),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| error.to_string().contains(expected)),
            "expected `{expected}` for `{source}`, got {:?}",
            parsed.errors()
        );
    }
}

/// each modifier on the definition kind it is documented for stays clean,
/// including the ones that read on both
#[test]
fn basedpython_a_modifier_on_its_own_definition_kind_parses() {
    for source in [
        "sealed class A: ...\n",
        "data class A:\n    x: int\n",
        "class A:\n    override def m(self): ...\n",
        "class A:\n    static def m(): ...\n",
        "class A:\n    class def m(cls): ...\n",
        "final class A: ...\n",
        "class A:\n    final def m(self): ...\n",
        "abstract class A: ...\n",
        "class A:\n    abstract def m(self): ...\n",
        "private class A: ...\n",
        "private def f(): ...\n",
        "public def f(): ...\n",
        "public private type X = int\n",
        "private public type X = int\n",
        "private protocol P: ...\n",
        "private enum class E:\n    case A\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            parsed.errors()
        );
    }
}

/// `late` prefixes a property's `var`; on a `def` or a `class` it modifies
/// nothing, and used to reach an `unreachable!` in the modifier chain
#[test]
fn basedpython_late_is_not_a_definition_modifier() {
    for source in [
        "late def f(): ...\n",
        "late class A: ...\n",
        "late async def f(): ...\n",
        "class A:\n    late def m(self): ...\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().iter().any(|error| {
                error
                    .to_string()
                    .contains("`late` is not a modifier on a `def` or a `class`")
            }),
            "expected the `late` error for `{source}`, got {:?}",
            parsed.errors()
        );
    }
}

/// `late var x: T` is the shape the keyword exists for, and stays valid
#[test]
fn basedpython_late_var_still_parses() {
    let parsed = parse_basedpython_module_with_errors("class C:\n    late var x: int\n");
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
}

#[test]
fn test_modifier_async_def() {
    // a modifier keyword on an `async def` — e.g. `contextlib`'s
    // `abstract async def __aexit__(...)`. previously the modifier was parsed as
    // a bare name and `async def` as a separate compound statement.
    let parsed = parse_basedpython_module(
        "\
class C:
    abstract async def f(self) -> int: ...
    final async def g(self) -> int: ...
",
    );
    let Some(Stmt::ClassDef(class)) = parsed.syntax().body.first() else {
        panic!("expected a class definition");
    };
    let methods: Vec<_> = class
        .body
        .iter()
        .filter_map(|stmt| match stmt {
            Stmt::FunctionDef(func) => Some(func),
            _ => None,
        })
        .collect();
    assert_eq!(methods.len(), 2);
    for method in methods {
        assert!(method.is_async, "the modifier must apply to an async def");
        // the modifier becomes one synthetic decorator
        assert_eq!(method.decorator_list.len(), 1);
    }
}

#[test]
fn test_anon_named_tuple_in_annotation() {
    let source = "a: (name: str, age: int)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_function_signature() {
    let source = "def f(x: (name: str, age: int)) -> (name: str, age: int): pass\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_single_field() {
    let source = "a: (name: str)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_trailing_comma() {
    let source = "a: (name: str, age: int,)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_value_construction() {
    let source = "a = (name=\"asdf\", age=20)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_value_complex_value() {
    let source = "a = (name=foo() + 1, age=x.y)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_value_trailing_comma() {
    let source = "a = (name=\"asdf\", age=20,)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_mixed_value() {
    let source = "a = (1, name=\"a\")\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_anon_named_tuple_mixed_type() {
    let source = "a: (int, name: str)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

/// a named field makes the tuple an anonymous named tuple wherever it comes, not only right after
/// the first positional one, while a marker or a variadic keeps it a parameter list
#[test]
fn test_anon_named_tuple_named_field_after_positionals() {
    let annotation_tuple = |source: &str| {
        let parsed = parse_basedpython_module(source);
        let Some(Stmt::AnnAssign(assign)) = parsed.suite().first().cloned() else {
            panic!("expected an annotated assignment in {source:?}");
        };
        let Expr::Tuple(tuple) = *assign.annotation else {
            panic!("expected a tuple annotation in {source:?}");
        };
        tuple
    };
    for source in [
        "a: (int, str, name: bytes)\n",
        "a: (int, b: str)\n",
        "a: (int, str, name: bytes, int)\n",
        "a: (int, (b := str), name: bytes)\n",
    ] {
        let tuple = annotation_tuple(source);
        assert!(tuple.is_anon_named_tuple, "{source:?}");
        assert!(!tuple.is_parameter_shape, "{source:?}");
    }
    // a parenthesized walrus is a positional element, not a field: it binds its target
    let tuple = annotation_tuple("a: (int, (b := str), name: bytes)\n");
    let Expr::Named(walrus) = &tuple.elts[1] else {
        panic!("expected the walrus as the second element");
    };
    assert!(walrus.label().is_none());
    for source in [
        "a: (int, /, name: str)\n",
        "a: (int, *, name: str)\n",
        "a: (int, *args: str)\n",
        "a: (int, **kw: str)\n",
    ] {
        let tuple = annotation_tuple(source);
        assert!(!tuple.is_anon_named_tuple, "{source:?}");
        assert!(tuple.is_parameter_shape, "{source:?}");
    }
}

#[test]
fn test_inline_protocol_type() {
    let source = "a: protocol(a: int; b: str; def f(self) -> int)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

/// `let a: T` is a read-only member, a member may still be named `let`, and a soft keyword names
/// a member like any other name
#[test]
fn test_inline_protocol_let_member() {
    let source = "a: protocol(let a: int; let: str; let match: int; type: str)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_inline_protocol_keyword_pack() {
    let source = "a: protocol(**Kwargs)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_inline_protocol_method_parameter_spec() {
    let source = "a: protocol(def f(self, x: int, /, *args: str, **kw: int) -> str | None)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_inline_protocol_multiline_trailing_semicolon() {
    let source = "a: protocol(\n    a: int;\n    def f(self) -> None;\n)\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

/// `protocol` is a soft keyword — a call to something named `protocol` still parses as a call.
#[test]
fn test_protocol_call_is_not_inline_protocol() {
    let source = "a = protocol(x)\nb = protocol()\nc = protocol(y := 1)\nd = protocol(z[1:2])\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript() {
    let source = "a: list[*]\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript_attribute() {
    let source = "a: collections.abc.Mapping[*]\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript_multi() {
    let source = "a: dict[*, *]\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript_triple() {
    let source = "a: X[*, *, *]\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript_mixed_str_then_star() {
    let source = "a: dict[str, *]\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript_mixed_star_then_int() {
    let source = "a: dict[*, int]\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript_mixed_middle_star() {
    let source = "a: X[int, *, str]\n";
    let parsed = parse_basedpython_module(source);
    insta::assert_debug_snapshot!(parsed.syntax());
}

#[test]
fn test_top_star_subscript_in_py_errors() {
    let parsed = crate::parse_unchecked("a: list[*]\n", ParseOptions::from(Mode::Module));
    let errors: Vec<_> = parsed.errors().iter().map(ToString::to_string).collect();
    assert!(
        errors.iter().any(|e| e.contains("bare `*`")),
        "expected parse error mentioning bare `*`, got: {errors:?}"
    );
}

/// The elements of the subscript annotation in `a: X[...]`.
fn annotation_slice_elements(module: &ModModule) -> &[Expr] {
    let [Stmt::AnnAssign(assign)] = module.body.as_slice() else {
        panic!("expected a single annotated assignment");
    };
    let Expr::Subscript(subscript) = assign.annotation.as_ref() else {
        panic!("expected a subscript annotation");
    };
    match subscript.slice.as_ref() {
        Expr::Tuple(tuple) if !tuple.parenthesized => &tuple.elts,
        single => std::slice::from_ref(single),
    }
}

/// The use-site variance of each element of the subscript annotation in
/// `a: X[...]`, with `None` where an element carries no variance keyword.
fn annotation_slice_variances(module: &ModModule) -> Vec<Option<UseSiteVariance>> {
    annotation_slice_elements(module)
        .iter()
        .map(|element| use_site_variance_marker(element).map(|(variance, _)| variance))
        .collect()
}

/// basedpython: every slice element takes a use-site variance keyword, not just
/// the first. `in` is a hard keyword and so never starts an expression, which
/// made it invisible to the comma-separated element path that later elements go
/// through, while `out` (a name) sailed past it.
#[test]
fn basedpython_use_site_variance_in_any_slice_element() {
    for (source, expected) in [
        ("a: dict[in str]\n", vec![Some(UseSiteVariance::In)]),
        (
            "a: dict[out int, in str]\n",
            vec![Some(UseSiteVariance::Out), Some(UseSiteVariance::In)],
        ),
        (
            "a: dict[int, in str]\n",
            vec![None, Some(UseSiteVariance::In)],
        ),
        (
            "a: X[in int, in out str, out bytes, int]\n",
            vec![
                Some(UseSiteVariance::In),
                Some(UseSiteVariance::InOut),
                Some(UseSiteVariance::Out),
                None,
            ],
        ),
        // a soft keyword is a name after `out` like after any other keyword, but
        // `out cast int` casts a variable named `out`
        ("a: list[out type[int]]\n", vec![Some(UseSiteVariance::Out)]),
        (
            "a: dict[int, out match]\n",
            vec![None, Some(UseSiteVariance::Out)],
        ),
        ("a: X[out cast int]\n", vec![None]),
        // `in out` is invariant only before a type: here `out` is the type
        ("a: X[in out]\n", vec![Some(UseSiteVariance::In)]),
        ("a: X[in out out]\n", vec![Some(UseSiteVariance::InOut)]),
    ] {
        let parsed = parse_basedpython_module(source);
        assert_eq!(
            annotation_slice_variances(parsed.syntax()),
            expected,
            "unexpected variances for `{source}`"
        );
    }
}

/// basedpython: a later element's marker range covers exactly the variance
/// keywords, the way the first element's does — the formatter reprints the
/// keywords from that range.
#[test]
fn basedpython_use_site_variance_marker_range_covers_the_keywords() {
    let source = "a: X[in out int, in str, out bytes]\n";
    let parsed = parse_basedpython_module(source);
    let keywords: Vec<&str> = annotation_slice_elements(parsed.syntax())
        .iter()
        .map(|element| {
            let Expr::Subscript(marker) = element else {
                panic!("expected a variance marker subscript");
            };
            &source[marker.value.range()]
        })
        .collect();
    assert_eq!(keywords, ["in out", "in", "out"]);
}

/// basedpython: a variance keyword is rejected in `.py` files wherever it
/// appears, not only in the first slice element.
#[test]
fn basedpython_use_site_variance_rejected_in_py() {
    for source in ["a: dict[in str]\n", "a: dict[int, in str]\n"] {
        let parsed = crate::parse_unchecked(source, ParseOptions::from(Mode::Module));
        let errors: Vec<_> = parsed.errors().iter().map(ToString::to_string).collect();
        assert!(
            errors
                .iter()
                .any(|error| error.contains("use-site variance keywords")),
            "expected a use-site variance error for `{source}`, got: {errors:?}"
        );
    }
}

#[test]
fn glued_circumflex_before_unary_is_xor_in_py() {
    // `a^-b`, `a^+b`, `a^~b` are valid standard Python — `a ^ (-b)` and friends.
    // basedpython reads a glued `^` before a unary sign as the postfix propagate
    // operator (`(a^) - b`), but that disambiguation must stay off in `.py`
    // mode: stealing it turns valid python into a parse error, which the
    // formatter ecosystem check (it parses `.py` with basedpython disabled)
    // counts as a syntax error and trips over.
    for source in ["a^-b\n", "a^+b\n", "a^~b\n"] {
        let parsed = crate::parse_unchecked(source, ParseOptions::from(Mode::Module));
        assert!(
            parsed.errors().is_empty(),
            "expected {source:?} to parse cleanly in .py mode, got: {:?}",
            parsed.errors()
        );
        let module = parsed.try_into_module().unwrap();
        let Some(Stmt::Expr(stmt)) = module.suite().first() else {
            panic!("expected an expression statement for {source:?}");
        };
        let Expr::BinOp(binop) = &*stmt.value else {
            panic!(
                "expected `a ^ <unary>` for {source:?}, got {:?}",
                stmt.value
            );
        };
        assert_eq!(binop.op, Operator::BitXor, "operator for {source:?}");
        assert!(
            matches!(&*binop.right, Expr::UnaryOp(_)),
            "rhs of {source:?} should be the unary operand, got {:?}",
            binop.right
        );
    }

    // the same glued source keeps its basedpython meaning in `.by`: a postfix
    // propagate followed by a binary subtract, i.e. `(a^) - b`
    let parsed = parse_basedpython_module("a^-b\n");
    let Some(Stmt::Expr(stmt)) = parsed.syntax().body.first() else {
        panic!("expected an expression statement");
    };
    let Expr::BinOp(binop) = &*stmt.value else {
        panic!("expected a binary op, got {:?}", stmt.value);
    };
    assert_eq!(binop.op, Operator::Sub);
    assert!(
        matches!(&*binop.left, Expr::UnaryOp(unary) if unary.op == UnaryOp::Propagate),
        "lhs should be the postfix propagate, got {:?}",
        binop.left
    );
}

#[test]
fn fstring_conversion_after_ternary_is_not_force_unwrap() {
    // the `!s` / `!r` in an interpolation is the conversion flag, not the
    // basedpython postfix force-unwrap. for a conditional the conversion lands
    // on the `else` tail, which must inherit the interpolation context so the
    // `!` isn't eaten as force-unwrap. regression: poetry's
    // `f"{p if not W else g(p)!s}"` became a spurious `.py` syntax error and
    // tipped the formatter ecosystem check over its allowed error count.
    for source in [
        r#"f"{a if b else c!s}""#,
        r#"f"{a if b else c!r:>{w}}""#,
        r#"f"{a if b else c if d else e!s}""#,
        r#"f"{x!r}""#,
        r#"f"{a + b!s}""#,
    ] {
        let parsed = crate::parse_unchecked(source, ParseOptions::from(Mode::Module));
        assert!(
            parsed.errors().is_empty(),
            "expected {source:?} to parse cleanly in .py mode, got: {:?}",
            parsed.errors()
        );
    }
}

/// The value of the first replacement field of the first f-string in `source`, parsed as
/// basedpython, together with its conversion flag.
fn first_interpolation(source: &str) -> (Expr, ruff_python_ast::ConversionFlag) {
    let parsed = parse_basedpython_module(source);
    let Some(Stmt::Expr(stmt)) = parsed.syntax().body.first() else {
        panic!("expected an expression statement for {source:?}");
    };
    let Expr::FString(fstring) = &*stmt.value else {
        panic!("expected an f-string for {source:?}, got {:?}", stmt.value);
    };
    let element = fstring
        .value
        .elements()
        .find_map(InterpolatedStringElement::as_interpolation)
        .unwrap_or_else(|| panic!("expected a replacement field in {source:?}"));
    ((*element.expression).clone(), element.conversion)
}

#[test]
fn force_unwrap_in_interpolation_where_no_conversion_can_follow() {
    // inside a replacement field a `!` normally introduces python's conversion
    // flag, so the postfix force-unwrap has to give way to it. but a conversion
    // is a single `s`/`r`/`a` before the field's `}` or its format spec, so a
    // `!` sitting directly in front of `}`, `:` or another `!` cannot be one —
    // there the `!` is the force-unwrap, and `f"{a!}"` no longer has to be
    // written `f"{(a!)}"` to be understood
    for source in [
        r#"f"{a!}""#,
        r#"f"{a!:>4}""#,
        r#"f"{a!!}""#,
        r#"f"{a?.b()!}""#,
    ] {
        let (expr, conversion) = first_interpolation(source);
        assert!(
            matches!(&expr, Expr::UnaryOp(unary) if unary.op == UnaryOp::Force),
            "expected the field of {source:?} to be a force-unwrap, got {expr:?}"
        );
        assert!(
            conversion.is_none(),
            "expected no conversion flag on {source:?}"
        );
    }

    // the conversion the `!` is usually reaching for keeps every spelling it has
    for (source, expected) in [
        (r#"f"{a!r}""#, ruff_python_ast::ConversionFlag::Repr),
        (r#"f"{a!s:>10}""#, ruff_python_ast::ConversionFlag::Str),
        (r#"f"{a!a}""#, ruff_python_ast::ConversionFlag::Ascii),
        (r#"f"{a=!r}""#, ruff_python_ast::ConversionFlag::Repr),
    ] {
        let (expr, conversion) = first_interpolation(source);
        assert_eq!(conversion, expected, "conversion flag of {source:?}");
        assert!(
            matches!(expr, Expr::Name(_)),
            "expected a plain name under the conversion of {source:?}, got {expr:?}"
        );
    }

    // `!` glued to `=` is the comparison operator, in a replacement field as
    // everywhere else, so `f"{a!=b}"` keeps meaning `a != b` and a force-unwrap
    // the author wants to print with `=` still needs `f"{(a!)=}"`
    let (expr, _) = first_interpolation(r#"f"{a!=b}""#);
    assert!(
        matches!(&expr, Expr::Compare(_)),
        "expected a comparison for `f\"{{a!=b}}\"`, got {expr:?}"
    );

    // a force-unwrap in front of the conversion's own `!` leaves the conversion
    // alone, so `f"{a!!r}"` unwraps `a` and prints its repr
    let (expr, conversion) = first_interpolation(r#"f"{a!!r}""#);
    assert_eq!(conversion, ruff_python_ast::ConversionFlag::Repr);
    assert!(
        matches!(&expr, Expr::UnaryOp(unary) if unary.op == UnaryOp::Force),
        "expected a force-unwrap under the conversion, got {expr:?}"
    );

    // a `.py` file has no force-unwrap to reach for, and `f"{x!}"` there is a
    // mistyped conversion — so python's own diagnostic is what it keeps
    for source in [r#"f"{a!}""#, r#"f"{a!:>4}""#] {
        let parsed = crate::parse_unchecked(source, ParseOptions::from(Mode::Module));
        let messages: Vec<String> = parsed.errors().iter().map(ToString::to_string).collect();
        assert!(
            messages
                .iter()
                .any(|message| message.contains("invalid conversion character")),
            "expected {source:?} to keep python's conversion diagnostic, got {messages:?}"
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("force-unwrap")),
            "expected {source:?} not to be reported as a force-unwrap, got {messages:?}"
        );
    }
}

/// the basedpython parse errors of `source`, in the order the parser raised them
fn basedpython_errors(source: &str) -> Vec<String> {
    let options = ParseOptions::from(Mode::Module).with_basedpython(true);
    crate::parse_unchecked(source, options)
        .errors()
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn string_tag_in_replacement_field() {
    // a replacement field holds an expression, and a tagged string is one. the quotes the tag
    // takes are any a nested string could take there
    for (source, conversion) in [
        (
            r#"f'{greet"hi {x}"}'"#,
            ruff_python_ast::ConversionFlag::None,
        ),
        (r#"f"{greet"hi"}""#, ruff_python_ast::ConversionFlag::None),
        (
            r#"f"{doc.text'a'!r:>{w}}""#,
            ruff_python_ast::ConversionFlag::Repr,
        ),
    ] {
        let (value, flag) = first_interpolation(source);
        let Expr::Call(call) = &value else {
            panic!("expected a tag call in {source:?}, got {value:?}");
        };
        assert!(call.is_string_tag, "{source:?}");
        assert!(
            matches!(call.arguments.args[0], Expr::TString(_)),
            "{source:?}"
        );
        assert_eq!(flag, conversion, "{source:?}");
    }
    // `.py` has no tags, and says so rather than expecting a `}`
    let parsed = crate::parse_unchecked(r#"f'{greet"hi"}'"#, ParseOptions::from(Mode::Module));
    assert_eq!(
        parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect::<Vec<_>>(),
        ["custom string tags are not valid in .py files"]
    );
}

/// whether `expr` is a `?!` whose operand is the name `name`
fn is_chained_force_of(expr: &Expr, name: &str) -> bool {
    matches!(
        expr,
        Expr::UnaryOp(unary) if unary.op == UnaryOp::ChainedForce
            && matches!(&*unary.operand, Expr::Name(operand) if operand.id.as_str() == name)
    )
}

#[test]
fn chained_force_unwrap() {
    assert!(is_chained_force_of(&single_expression("a?!\n"), "a"));

    // a trailer after it extends it, as a trailer after a `?.` does
    let Expr::Call(call) = single_expression("a?!.b()\n") else {
        panic!("expected a call");
    };
    let Expr::Attribute(attribute) = &*call.func else {
        panic!("expected an attribute callee");
    };
    assert!(is_chained_force_of(&attribute.value, "a"));

    // a plain `!` after it is a force-unwrap of its own
    let Expr::UnaryOp(force) = single_expression("a?!!\n") else {
        panic!("expected a force-unwrap");
    };
    assert_eq!(force.op, UnaryOp::Force);
    assert!(is_chained_force_of(&force.operand, "a"));

    // a `?.` link before it is its operand
    let Expr::UnaryOp(unary) = single_expression("a?.b?!\n") else {
        panic!("expected a chained force-unwrap");
    };
    assert_eq!(unary.op, UnaryOp::ChainedForce);
    assert!(matches!(&*unary.operand, Expr::Attribute(attribute) if attribute.optional));
}

#[test]
fn chained_force_unwrap_is_one_operator() {
    // a `?` apart from the `!` is the optional type marker, which no `!` follows
    let options = ParseOptions::from(Mode::Module).with_basedpython(true);
    let parsed = crate::parse_unchecked("a? !\n", options);
    assert!(!parsed.errors().is_empty());
    let Some(Stmt::Expr(statement)) = parsed.syntax().as_module().and_then(|m| m.body.first())
    else {
        panic!("expected an expression statement: {:?}", parsed.syntax());
    };
    assert!(
        matches!(&*statement.value, Expr::UnaryOp(unary) if unary.op == UnaryOp::Optional),
        "{:?}",
        statement.value
    );
    // a `!=` after the marker compares, as it always did
    let expr = single_expression("a?!=b\n");
    assert!(expr.is_compare_expr(), "{expr:?}");
}

#[test]
fn chained_force_unwrap_in_interpolation() {
    for source in [r#"f"{a?!}""#, r#"f"{a?!:>4}""#, r#"f"{a?!!r}""#] {
        let (expr, _) = first_interpolation(source);
        assert!(
            is_chained_force_of(&expr, "a"),
            "expected the field of {source:?} to be a chained force-unwrap, got {expr:?}"
        );
    }
    // where a conversion can follow the `!`, the `?` is the marker and the `!` the conversion
    let (expr, conversion) = first_interpolation(r#"f"{a?!r}""#);
    assert!(
        matches!(&expr, Expr::UnaryOp(unary) if unary.op == UnaryOp::Optional),
        "{expr:?}"
    );
    assert_eq!(conversion, ruff_python_ast::ConversionFlag::Repr);
}

#[test]
fn chained_force_unwrap_in_front_of_a_debug_equal_is_refused() {
    // as for a `!`, both spellings of a `?!` in front of a replacement field's `=` are refused,
    // and the refusal names the operator that was written
    for source in [r#"f"{a?!=}""#, r#"f"{a?! = }""#, r#"f"{a?!=:>4}""#] {
        let messages = basedpython_errors(source);
        assert!(
            messages
                .first()
                .is_some_and(|message| message.contains(r#"f"{(a?!) = }""#)),
            "expected {source:?} to be refused with the parenthesised spelling, got {messages:?}"
        );
    }
    assert_eq!(basedpython_errors(r#"f"{a?!=b}""#), Vec::<String>::new());
}

#[test]
fn chained_force_unwrap_is_not_python() {
    let parsed = crate::parse_unchecked("a?!\n", ParseOptions::from(Mode::Module));
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.to_string().contains("`?!`")),
        "{:?}",
        parsed.errors()
    );
}

#[test]
fn force_unwrap_in_front_of_a_debug_equal_is_refused() {
    // a `!` in front of a replacement field's `=` is the one place the force-unwrap
    // cannot be claimed. the lexer glues `!=`, so `f"{a!=}"` and `f"{a! = }"` would
    // differ only by a space — and `f"{a!=b}"` is a comparison that has to stay one,
    // so a space would be deciding which operator was written. python's grammar never
    // does that, and neither do we: both spellings are refused, and the refusal names
    // the parenthesised form that does work
    for source in [
        r#"f"{a!=}""#,
        r#"f"{a!= }""#,
        r#"f"{a!=:>4}""#,
        r#"f"{a!=!r}""#,
        r#"f"{a! = }""#,
        r#"f"{a! =}""#,
        r#"f"{a ! = }""#,
        r#"f"{a! =:>4}""#,
    ] {
        let messages = basedpython_errors(source);
        assert!(
            messages
                .first()
                .is_some_and(|message| message.contains(r#"f"{(a!) = }""#)),
            "expected {source:?} to be refused with the parenthesised spelling, got {messages:?}"
        );
    }

    // every comparison keeps its meaning, however it is spaced and whatever follows it
    for source in [
        r#"f"{a!=b}""#,
        r#"f"{a != b}""#,
        r#"f"{a!=-1}""#,
        r#"f"{d[a!=b] = }""#,
        r#"f"{(a != b)}""#,
    ] {
        assert_eq!(
            basedpython_errors(source),
            Vec::<String>::new(),
            "expected {source:?} to parse"
        );
    }

    // the parenthesised spelling the refusal names really does work, and a field with
    // no `!` in front of its `=` is python's own
    for source in [
        r#"f"{(a!) = }""#,
        r#"f"{(a!)=}""#,
        r#"f"{a = }""#,
        r#"f"{a=!r}""#,
    ] {
        assert_eq!(
            basedpython_errors(source),
            Vec::<String>::new(),
            "expected {source:?} to parse"
        );
    }

    // a `.py` file has no force-unwrap to reach for, so it keeps python's own wording
    for source in [r#"f"{a!=}""#, r#"f"{a! = }""#] {
        let messages: Vec<String> =
            crate::parse_unchecked(source, ParseOptions::from(Mode::Module))
                .errors()
                .iter()
                .map(ToString::to_string)
                .collect();
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("force-unwrap")),
            "expected {source:?} to keep python's own diagnostic, got {messages:?}"
        );
    }
}

#[test]
fn normal_python_unaffected() {
    let src = format!("x = {}1{}", "(".repeat(50), ")".repeat(50));
    parse_module(&src).unwrap();
}

/// The module range of a cell-wise parse matches a whole-source parse, so that offsets in the
/// notebook's trailing newline (for example, past the end of an empty last cell) are inside it.
#[test]
fn cells_module_range_spans_source() {
    // Two cells, `x = 1` and an empty one, each followed by a `\n` separator.
    let source = "x = 1\n\n";
    let ranges = [
        TextRange::new(TextSize::new(0), TextSize::new(5)),
        TextRange::empty(TextSize::new(6)),
    ];

    let parsed = parse_cells_unchecked(source, ranges, &ParseOptions::from(Mode::Ipython));

    assert_eq!(
        parsed.syntax().range(),
        parse_module(source).unwrap().syntax().range()
    );
}

#[cfg(all(
    feature = "stacker",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
mod stack_growth {
    use std::assert_matches;

    use ruff_python_ast::Stmt;

    use crate::{Mode, ParseOptions, parse_module};

    // Keep recursive ASTs shallow enough for Windows's 1 MiB test-thread stacks.
    const RECURSIVE_AST_TEST_DEPTH: usize = 1_000;

    #[test]
    fn nested_parens_grow_stack() {
        let src = format!("{}1{}", "(".repeat(1_000), ")".repeat(1_000));
        let parsed = stacker::grow(32 * 1024, || parse_module(&src));
        assert!(parsed.is_ok());
    }

    #[test]
    fn deeply_nested_receiver_callables_grow_stack() {
        // basedpython `T.(...) -> R` opens a bracket and recurses through its
        // return type, so a deep chain has to grow the stack rather than overflow it
        let depth = RECURSIVE_AST_TEST_DEPTH;
        let src = format!("f: {}int{} -> str", "a.(".repeat(depth), ")".repeat(depth));
        let parsed = stacker::grow(32 * 1024, || {
            crate::parse_unchecked(
                &src,
                ParseOptions::from(ruff_python_ast::PySourceType::BasedPython),
            )
        });
        // reaching here at all is the point: the parse completes instead of
        // overflowing the stack
        assert_matches!(parsed.syntax(), crate::Mod::Module(_));
    }

    #[test]
    fn deep_nesting_preserves_surrounding_statements() {
        let src = format!(
            "before = 1\n{}1{}\nafter = 2\n",
            "(".repeat(1_000),
            ")".repeat(1_000),
        );
        let parsed = parse_module(&src).unwrap();

        assert_matches!(parsed.suite().first(), Some(Stmt::Assign(_)));
        assert_matches!(parsed.suite().last(), Some(Stmt::Assign(_)));
    }

    #[test]
    fn nested_def_blocks_grow_stack() {
        // Each nested function crosses the suite boundary where the parser rechecks the stack.
        let depth = RECURSIVE_AST_TEST_DEPTH;
        let mut src = String::new();
        for i in 0..depth {
            src.push_str(&"\t".repeat(i));
            src.push_str("def f():\n");
        }
        src.push_str(&"\t".repeat(depth));
        src.push_str("pass\n");
        parse_module(&src).unwrap();
    }

    #[test]
    fn nested_lists_grow_stack() {
        let src = format!("{}1{}", "[".repeat(1_000), "]".repeat(1_000));
        parse_module(&src).unwrap();
    }

    #[test]
    fn nested_calls_grow_stack() {
        let src = format!("x = {}1{}", "f(".repeat(1_000), ")".repeat(1_000));
        parse_module(&src).unwrap();
    }

    #[test]
    fn nested_subscripts_grow_stack() {
        let src = format!("x = {}1{}", "a[".repeat(1_000), "]".repeat(1_000));
        parse_module(&src).unwrap();
    }

    #[test]
    fn nested_match_patterns_grow_stack() {
        // Deeply parenthesised match patterns — exercises pattern-parsing
        // instrumentation in addition to statement / expression paths.
        let mut src = String::from("match x:\n case ");
        for _ in 0..600 {
            src.push('(');
        }
        src.push('y');
        for _ in 0..600 {
            src.push(')');
        }
        src.push_str(": pass\n");
        parse_module(&src).unwrap();
    }

    #[test]
    fn nested_invalid_mapping_pattern_keys_grow_stack() {
        let depth = 512;
        let src = format!(
            "match value:\n    case {}0{}:\n        pass\n",
            "{".repeat(depth),
            ": 0}".repeat(depth)
        );
        let parsed = crate::parse_unchecked(&src, ParseOptions::from(Mode::Module));
        assert!(!parsed.errors().is_empty());
    }

    #[test]
    fn binary_paren_interplay_grows_stack() {
        // `1+(1+(1+(1+...)))` — each level alternates a binary operator and a
        // parenthesised sub-expression, exactly like the pattern described in
        // the tracking issue.
        let depth = RECURSIVE_AST_TEST_DEPTH;
        let mut src = String::new();
        for _ in 0..depth {
            src.push_str("1+(");
        }
        src.push('1');
        for _ in 0..depth {
            src.push(')');
        }
        parse_module(&src).unwrap();
    }

    #[test]
    fn right_assoc_pow_chain_grows_stack() {
        // `1**1**1**...**1` — `**` is right-associative, so the right operand
        // is parsed by a recursive `parse_binary_expression_or_higher` call
        // *without* any intervening parentheses or atom nesting. This exercises
        // the binary-expression recursion path directly, unlike the
        // `1+(1+(...))` interplay test which recurses through parenthesised
        // atoms.
        let depth = RECURSIVE_AST_TEST_DEPTH;
        let mut src = String::with_capacity(depth * 3 + 1);
        for _ in 0..depth {
            src.push_str("1**");
        }
        src.push('1');
        parse_module(&src).unwrap();
    }

    #[test]
    fn ternary_else_chain_grows_stack() {
        // `1 if 1 else 1 if 1 else ...` — the `else` operand recurses at the
        // conditional layer (`parse_if_expression` -> `orelse`), which is not
        // covered by the binary-expression guard.
        let depth = RECURSIVE_AST_TEST_DEPTH;
        let mut src = String::with_capacity(depth * 12 + 1);
        for _ in 0..depth {
            src.push_str("1 if 1 else ");
        }
        src.push('1');
        parse_module(&src).unwrap();
    }

    #[test]
    fn nested_lambda_chain_grows_stack() {
        // `lambda: lambda: lambda: ...` — the lambda body recurses at the
        // conditional layer (`parse_lambda_expr` -> body), bypassing the
        // binary-expression guard entirely.
        let depth = RECURSIVE_AST_TEST_DEPTH;
        let mut src = String::from("x = ");
        for _ in 0..depth {
            src.push_str("lambda: ");
        }
        src.push('1');
        parse_module(&src).unwrap();
    }

    #[test]
    fn invalid_async_chain_grows_stack() {
        let source = format!("{}x = 1\n", "async ".repeat(5_000));
        let parsed = crate::parse_unchecked(&source, ParseOptions::from(Mode::Module));
        assert!(!parsed.errors().is_empty());
    }

    #[test]
    fn nested_unary_chains_grow_stack() {
        let depth = 300;
        let source = format!("{}1\n", "-~+".repeat(depth));
        parse_module(&source).unwrap();

        let source = format!("{}True\n", "not ".repeat(depth));
        parse_module(&source).unwrap();
    }
}

#[test]
fn basedpython_type_param_bound_range_parse() {
    // `T: Lower..Upper` records both ends; `bound` stays the upper end
    let parsed = parse_basedpython_module("class C[T: int..object]: ...\n");
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single class definition");
    };
    let type_params = class.type_params.as_ref().expect("type params");
    let [TypeParam::TypeVar(type_var)] = type_params.type_params.as_slice() else {
        panic!("expected a single type variable");
    };
    assert_eq!(
        type_var
            .lower_bound
            .as_ref()
            .and_then(|expr| expr.as_name_expr())
            .map(|name| name.id.as_str()),
        Some("int")
    );
    assert_eq!(
        type_var
            .bound
            .as_ref()
            .and_then(|expr| expr.as_name_expr())
            .map(|name| name.id.as_str()),
        Some("object")
    );
}

#[test]
fn basedpython_plain_bound_has_no_lower_end() {
    let parsed = parse_basedpython_module("class C[T: object]: ...\n");
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single class definition");
    };
    let [TypeParam::TypeVar(type_var)] = class
        .type_params
        .as_ref()
        .expect("type params")
        .type_params
        .as_slice()
    else {
        panic!("expected a single type variable");
    };
    assert!(type_var.lower_bound.is_none());
    assert!(type_var.bound.is_some());
}

#[test]
fn basedpython_type_param_bound_range_requires_both_ends() {
    // a range needs both ends, and degrades to the end it does have
    for source in ["class C[T: int..]: ...\n", "class C[T: ..int]: ...\n"] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| matches!(error.error, ParseErrorType::IncompleteTypeParamBoundRange)),
            "expected an incomplete-range error for {source:?}, got {:?}",
            parsed.errors()
        );
        let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single class definition");
        };
        let [TypeParam::TypeVar(type_var)] = class
            .type_params
            .as_ref()
            .expect("type params")
            .type_params
            .as_slice()
        else {
            panic!("expected a single type variable");
        };
        assert!(type_var.lower_bound.is_none(), "{source:?}");
        assert!(type_var.bound.is_some(), "{source:?}");
    }
}

#[test]
fn type_param_bound_range_is_basedpython_only() {
    // in a `.py` file the range is rejected and degrades to its upper end
    let parsed = crate::Parser::new(
        "class C[T: int..object]: ...\n",
        ParseOptions::from(Mode::Module),
    )
    .parse()
    .try_into_module()
    .expect("expected a module");
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| matches!(error.error, ParseErrorType::BasedPythonOnly(_))),
        "expected a basedpython-only error, got {:?}",
        parsed.errors()
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single class definition");
    };
    let [TypeParam::TypeVar(type_var)] = class
        .type_params
        .as_ref()
        .expect("type params")
        .type_params
        .as_slice()
    else {
        panic!("expected a single type variable");
    };
    assert!(type_var.lower_bound.is_none());
    assert_eq!(
        type_var
            .bound
            .as_ref()
            .and_then(|expr| expr.as_name_expr())
            .map(|name| name.id.as_str()),
        Some("object")
    );
}

#[test]
fn type_param_bound_range_missing_end_is_basedpython_only() {
    // an incomplete range in a `.py` file is rejected for being a range at all, rather than being
    // told how to complete a range that has no spelling here. the incomplete-range error is
    // suppressed as a cascade because `add_error` keeps only the first error at an offset
    let parsed = crate::Parser::new("class C[T: ..int]: ...\n", ParseOptions::from(Mode::Module))
        .parse()
        .try_into_module()
        .expect("expected a module");
    let kinds: Vec<_> = parsed.errors().iter().map(|error| &error.error).collect();
    assert!(
        matches!(kinds.as_slice(), [ParseErrorType::BasedPythonOnly(_)]),
        "expected only a basedpython-only error, got {kinds:?}"
    );
}

#[test]
fn spaced_dots_are_not_a_bound_range() {
    // `..` has to be written as one unit; `a . . b` stays a malformed attribute access
    let parsed = parse_basedpython_module_with_errors("class C[T: int . . object]: ...\n");
    assert!(
        !parsed.errors().is_empty(),
        "expected `int . . object` to be rejected"
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single class definition");
    };
    let [TypeParam::TypeVar(type_var)] = class
        .type_params
        .as_ref()
        .expect("type params")
        .type_params
        .as_slice()
    else {
        panic!("expected a single type variable");
    };
    assert!(type_var.lower_bound.is_none());
}

/// The `reified` flag of each type parameter of the module's single function.
fn function_type_param_reification(module: &ModModule) -> Vec<bool> {
    let [Stmt::FunctionDef(function)] = module.body.as_slice() else {
        panic!("expected a single function definition");
    };
    function
        .type_params
        .as_ref()
        .expect("type params")
        .type_params
        .iter()
        .map(TypeParam::is_reified)
        .collect()
}

#[test]
fn basedpython_reified_type_param_parses_for_every_kind() {
    for (source, expected) in [
        ("def f[reified T](): ...\n", vec![true]),
        ("def f[reified *Ts](): ...\n", vec![true]),
        ("def f[reified **Kwargs](): ...\n", vec![true]),
        ("def f[T, reified U](): ...\n", vec![false, true]),
        ("def f[reified T: int = str](): ...\n", vec![true]),
    ] {
        let parsed = parse_basedpython_module(source);
        assert_eq!(
            function_type_param_reification(parsed.syntax()),
            expected,
            "unexpected reification for {source:?}"
        );
    }
}

/// `out` is a keyword only before a name, so it can also name a type parameter
#[test]
fn basedpython_out_names_a_type_param_where_no_name_follows() {
    use ruff_python_ast::Variance;

    for (source, expected) in [
        ("class C[out T]: ...\n", ("T", Some(Variance::Covariant))),
        ("class C[out]: ...\n", ("out", None)),
        ("class C[out: int]: ...\n", ("out", None)),
        ("class C[out = int]: ...\n", ("out", None)),
        ("class C[in out T]: ...\n", ("T", Some(Variance::Invariant))),
        (
            "class C[in out]: ...\n",
            ("out", Some(Variance::Contravariant)),
        ),
        (
            "class C[out match]: ...\n",
            ("match", Some(Variance::Covariant)),
        ),
        ("class C[reified out]: ...\n", ("out", None)),
        (
            "class C[out reified]: ...\n",
            ("reified", Some(Variance::Covariant)),
        ),
        (
            "class C[reified out out]: ...\n",
            ("out", Some(Variance::Covariant)),
        ),
        // `reified` takes the same names a variance keyword does
        ("class C[reified match]: ...\n", ("match", None)),
    ] {
        let parsed = parse_basedpython_module(source);
        assert!(
            parsed.errors().is_empty(),
            "{source:?}: {:?}",
            parsed.errors()
        );
        let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single class definition");
        };
        let [TypeParam::TypeVar(type_var)] = class
            .type_params
            .as_ref()
            .expect("type params")
            .type_params
            .as_slice()
        else {
            panic!("expected a single type variable");
        };
        assert_eq!(
            (type_var.name.id.as_str(), type_var.variance),
            expected,
            "unexpected reading of {source:?}"
        );
    }
}

#[test]
fn basedpython_reified_precedes_the_variance_keywords() {
    let parsed = parse_basedpython_module("class C[reified in out T]: ...\n");
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single class definition");
    };
    let [TypeParam::TypeVar(type_var)] = class
        .type_params
        .as_ref()
        .expect("type params")
        .type_params
        .as_slice()
    else {
        panic!("expected a single type variable");
    };
    assert!(type_var.is_reified);
    assert_eq!(
        type_var.variance,
        Some(ruff_python_ast::Variance::Invariant)
    );
    assert_eq!(type_var.name.id.as_str(), "T");
}

#[test]
fn reified_alone_is_a_type_parameter_name() {
    // the modifier is a soft keyword: without a parameter after it, `reified`
    // is the parameter's own name
    for source in [
        "def f[reified](): ...\n",
        "def f[reified: int](): ...\n",
        "def f[reified = int](): ...\n",
        "def f[reified, T](): ...\n",
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::FunctionDef(function)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single function definition");
        };
        let first = &function
            .type_params
            .as_ref()
            .expect("type params")
            .type_params[0];
        assert_eq!(first.name().id.as_str(), "reified", "for {source:?}");
        assert!(!first.is_reified(), "for {source:?}");
    }
}

#[test]
fn reified_type_param_is_basedpython_only() {
    // in a `.py` file the modifier is rejected, but still consumed so the rest
    // of the list parses
    let parsed = crate::Parser::new(
        "def f[reified T](): ...\n",
        ParseOptions::from(Mode::Module),
    )
    .parse()
    .try_into_module()
    .expect("expected a module");
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| matches!(error.error, ParseErrorType::BasedPythonOnly(_))),
        "expected a basedpython-only error, got {:?}",
        parsed.errors()
    );
    assert_eq!(function_type_param_reification(parsed.syntax()), vec![true]);
}

#[test]
fn basedpython_type_param_separators_parse() {
    // `/` and a bare `*` divide a type parameter list the way they divide a
    // value parameter list
    let parsed = parse_basedpython_module("class C[A, /, B, *, D]: ...\n");
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single class definition");
    };
    let type_params = class.type_params.as_ref().expect("type params");
    let names: Vec<&str> = type_params.iter().map(|tp| tp.name().as_str()).collect();
    assert_eq!(names, ["A", "B", "D"]);
    assert_eq!(type_params.separators.positional_only_count, Some(1));
    assert_eq!(type_params.separators.keyword_only_start, Some(2));
}

#[test]
fn basedpython_type_param_star_tuple_is_not_a_separator() {
    // a `*Ts` type variable tuple is a parameter, not a keyword-only marker
    let parsed = parse_basedpython_module("class C[A, *Ts, B]: ...\n");
    assert!(
        parsed.errors().is_empty(),
        "unexpected parse errors: {:?}",
        parsed.errors()
    );
    let [Stmt::ClassDef(class)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single class definition");
    };
    let type_params = class.type_params.as_ref().expect("type params");
    assert!(type_params.separators.is_empty());
    assert_eq!(type_params.type_params.len(), 3);
}

#[test]
fn basedpython_type_param_separators_are_basedpython_only() {
    // in plain python `/` inside a type parameter list is a syntax error
    let has_error = match parse("class C[A, /, B]: ...\n", ParseOptions::from(Mode::Module)) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(
        has_error,
        "`/` in a python type parameter list should be an error"
    );
}

#[test]
fn basedpython_type_param_separator_misuse_reports() {
    for source in [
        "class C[/, A]: ...\n",
        "class C[A, *]: ...\n",
        "class C[A, *, B, *, D]: ...\n",
        "class C[A, /, B, /, D]: ...\n",
        "class C[A, *, B, /, D]: ...\n",
    ] {
        let has_error = match parse(
            source,
            ParseOptions::from(Mode::Module).with_basedpython(true),
        ) {
            Ok(parsed) => !parsed.errors().is_empty(),
            Err(_) => true,
        };
        assert!(has_error, "expected a parse error for `{source}`");
    }
}

#[test]
fn basedpython_raises_clause_parses() {
    let parsed = parse_basedpython_module(
        "def a() raises TypeError: ...\n\
         def b() -> int raises TypeError | ValueError: ...\n\
         def c() raises Never: ...\n\
         def d() raises ...: ...\n\
         def e() raises not TypeError: ...\n\
         def f() -> int: ...\n\
         async def g() raises TypeError: ...\n\
         def h() raises TypeError\n",
    );

    let raises: Vec<bool> = parsed
        .syntax()
        .body
        .iter()
        .map(|stmt| {
            let Stmt::FunctionDef(function) = stmt else {
                panic!("expected function definitions");
            };
            function.raises.is_some()
        })
        .collect();

    assert_eq!(
        raises,
        [true, true, true, true, true, false, true, true],
        "every `raises` clause should be recorded, and only those"
    );
}

#[test]
fn basedpython_raises_clause_follows_an_optional_return() {
    // `bool? raises E` is an optional return with a clause, not the result type
    // `bool ? raises` with a stray `E` after it
    let parsed = parse_basedpython_module("def f() -> bool? raises TypeError: ...\n");
    let Stmt::FunctionDef(function) = &parsed.syntax().body[0] else {
        panic!("expected a function definition");
    };
    assert!(function.raises.is_some(), "the clause should be recorded");
    assert!(
        matches!(
            function.returns.as_deref(),
            Some(Expr::UnaryOp(unary)) if unary.op == UnaryOp::Optional
        ),
        "the return type should be the optional `bool?`"
    );
}

#[test]
fn basedpython_callable_type_raises_clause_parses() {
    let source = "a: (int) -> str raises ValueError\n\
                  b: (int) -> str raises (ValueError | KeyError)\n\
                  c: (int) -> str raises ValueError | None\n\
                  d: (int) -> str\n\
                  def f() -> ((int) -> str raises ValueError): ...\n\
                  def g() -> ((int) -> str) raises ValueError: ...\n";
    let parsed = parse_basedpython_module(source);

    let callable = |annotation: &Expr| -> ruff_python_ast::ExprCallableType {
        match annotation {
            Expr::CallableType(callable) => callable.clone(),
            Expr::BinOp(union) => match union.left.as_ref() {
                Expr::CallableType(callable) => callable.clone(),
                other => panic!("expected a callable type, found {other:?}"),
            },
            other => panic!("expected a callable type, found {other:?}"),
        }
    };
    let clauses: Vec<Option<&str>> = parsed
        .syntax()
        .body
        .iter()
        .map(|stmt| {
            let annotation = match stmt {
                Stmt::AnnAssign(assign) => assign.annotation.as_ref(),
                Stmt::FunctionDef(function) => function.returns.as_deref().unwrap(),
                other => panic!("unexpected statement {other:?}"),
            };
            callable(annotation)
                .raises()
                .map(|raises| &source[raises.range()])
        })
        .collect();

    // the clause stops before `|`, so `c` is a union of a callable and `None`, and
    // the parentheses say whether a clause after a callable return type is the
    // callable's or the `def`'s
    assert_eq!(
        clauses,
        [
            Some("ValueError"),
            Some("ValueError | KeyError"),
            Some("ValueError"),
            None,
            Some("ValueError"),
            None,
        ]
    );
    let def_clauses: Vec<bool> = parsed.syntax().body[4..]
        .iter()
        .map(|stmt| match stmt {
            Stmt::FunctionDef(function) => function.raises.is_some(),
            other => panic!("unexpected statement {other:?}"),
        })
        .collect();
    assert_eq!(def_clauses, [false, true]);
}

#[test]
fn basedpython_predicate_else_parses() {
    let source = "def f(x: object) -> x is int else x is not bool: ...\n\
                  def g(x: object) -> x is int else False: ...\n\
                  def h(x: object) -> x is int else x is not bool raises KeyError: ...\n";
    let parsed = parse_basedpython_module(source);
    let shapes: Vec<(&str, &str, bool)> = parsed
        .syntax()
        .body
        .iter()
        .map(|stmt| {
            let Stmt::FunctionDef(function) = stmt else {
                panic!("expected a function definition");
            };
            let Some(Expr::PredicateElse(predicate)) = function.returns.as_deref() else {
                panic!("expected a narrowing predicate with `else`");
            };
            (
                &source[predicate.when_true.range()],
                &source[predicate.when_false.range()],
                function.raises.is_some(),
            )
        })
        .collect();
    assert_eq!(
        shapes,
        [
            ("x is int", "x is not bool", false),
            ("x is int", "False", false),
            ("x is int", "x is not bool", true),
        ]
    );
}

#[test]
fn basedpython_predicate_else_is_basedpython_only() {
    let has_error = match parse(
        "def f(x: object) -> x is int else False: ...\n",
        ParseOptions::from(Mode::Module),
    ) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(
        has_error,
        "a narrowing predicate with `else` should be a .py syntax error"
    );
}

#[test]
fn basedpython_predicate_else_is_not_parsed_in_python() {
    // python's own recovery reads the `else` as where the `:` was expected, so the return
    // annotation is the comparison alone
    let parsed = parse_unchecked(
        "def f(x: object) -> x is int else False: ...\n",
        ParseOptions::from(Mode::Module),
    );
    let Some(Stmt::FunctionDef(function)) = parsed
        .syntax()
        .as_module()
        .and_then(|module| module.body.first())
    else {
        panic!("expected a function definition");
    };
    assert!(
        matches!(function.returns.as_deref(), Some(Expr::Compare(_))),
        "the return annotation should stop before `else`, found {:?}",
        function.returns
    );
}

#[test]
fn basedpython_raises_clause_after_a_callable_return_needs_parentheses() {
    for source in [
        "def f() -> () -> None raises KeyError: ...\n",
        "x: (int) -> () -> None raises KeyError\n",
        "def f() -> None | () -> None raises KeyError: ...\n",
        "def f(x: object) -> x is () -> None raises KeyError: ...\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().iter().any(|error| error
                .error
                .to_string()
                .contains("a `raises` clause after a callable return type is ambiguous")),
            "`{source}` should ask for parentheses, found {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_raises_clause_inside_parentheses_is_not_ambiguous() {
    for source in [
        "def f() -> None | (() -> None raises KeyError): ...\n",
        "def f() -> (None | () -> None) raises KeyError: ...\n",
        "def f() -> list[() -> None raises KeyError]: ...\n",
    ] {
        parse_basedpython_module(source);
    }
}

#[test]
fn basedpython_callable_raises_clause_takes_not() {
    let parsed = parse_basedpython_module("x: () -> int raises not TypeError\n");
    let Some(Stmt::AnnAssign(assign)) = parsed.syntax().body.first() else {
        panic!("expected an annotated assignment");
    };
    let Expr::CallableType(callable) = assign.annotation.as_ref() else {
        panic!("expected a callable type");
    };
    assert!(
        matches!(
            callable.raises(),
            Some(Expr::UnaryOp(ast::ExprUnaryOp {
                op: UnaryOp::Not,
                ..
            }))
        ),
        "expected `raises not TypeError`, found {:?}",
        callable.raises()
    );
}

#[test]
fn basedpython_raises_clause_is_basedpython_only() {
    let has_error = match parse(
        "def f() raises TypeError: ...\n",
        ParseOptions::from(Mode::Module),
    ) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(has_error, "a `raises` clause should be a .py syntax error");
}

#[test]
fn basedpython_raises_clause_without_a_type_reports() {
    let parsed = parse_basedpython_module_with_errors("def f() raises: ...\n");
    assert!(
        !parsed.errors().is_empty(),
        "a bare `raises` should report a missing type expression"
    );
}

#[test]
fn basedpython_raises_is_still_an_identifier() {
    // `raises` is a soft keyword: it only introduces the clause between a
    // function header and its body, and stays an ordinary name everywhere else
    for source in [
        "raises = 1\n",
        "raises: int = 1\n",
        "def raises(): ...\n",
        "def f(raises): ...\n",
        "def f() -> raises: ...\n",
        "x = raises\n",
    ] {
        parse_basedpython_module(source);
    }
}

#[test]
fn basedpython_if_let_clauses_carry_a_pattern() {
    let parsed = parse_basedpython_module(
        "if let int(n) := v:\n    pass\nelif let str(s) := v:\n    pass\nelse:\n    pass\n",
    );
    let [Stmt::If(if_stmt)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single if statement");
    };
    assert!(if_stmt.pattern.is_some(), "the `if` clause has a pattern");
    assert!(
        matches!(&*if_stmt.test, Expr::Name(name) if name.id.as_str() == "v"),
        "the test is the subject the pattern matches against"
    );
    let [elif, else_clause] = if_stmt.elif_else_clauses.as_slice() else {
        panic!("expected an elif and an else clause");
    };
    assert!(elif.pattern.is_some(), "the `elif` clause has a pattern");
    assert!(
        else_clause.pattern.is_none() && else_clause.test.is_none(),
        "an `else` clause has neither pattern nor test"
    );
}

#[test]
fn basedpython_if_let_accepts_every_pattern_form() {
    for source in [
        "if let 1 := v:\n    pass\n",
        "if let None := v:\n    pass\n",
        "if let x := v:\n    pass\n",
        "if let [a, b] := v:\n    pass\n",
        "if let a, b := v:\n    pass\n",
        "if let {'k': a} := v:\n    pass\n",
        "if let C(x=1) := v:\n    pass\n",
        "if let int() | str() := v:\n    pass\n",
        "if let int() as n := v:\n    pass\n",
        "if let mod.CONST := v:\n    pass\n",
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::If(if_stmt)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single if statement for `{source}`");
        };
        assert!(
            if_stmt.pattern.is_some(),
            "expected a pattern in `{source}`"
        );
    }
}

#[test]
fn basedpython_if_let_is_still_an_identifier() {
    // `let` only introduces a pattern when a complete pattern followed by `:=`
    // parses; everywhere else it stays an ordinary name
    for source in [
        "if let:\n    pass\n",
        "if let := f():\n    pass\n",
        "if let == 3:\n    pass\n",
        "if let(x):\n    pass\n",
        "if let and other:\n    pass\n",
        "if x:\n    pass\nelif let:\n    pass\n",
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::If(if_stmt)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single if statement for `{source}`");
        };
        assert!(
            if_stmt.pattern.is_none()
                && if_stmt
                    .elif_else_clauses
                    .iter()
                    .all(|clause| clause.pattern.is_none()),
            "`let` should stay an identifier in `{source}`"
        );
    }
}

#[test]
fn basedpython_if_let_is_basedpython_only() {
    let has_error = match parse(
        "if let int(n) := v:\n    pass\n",
        ParseOptions::from(Mode::Module),
    ) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(has_error, "`if let` should be a .py syntax error");
}

#[test]
fn basedpython_type_modifier_prefix() {
    use ruff_python_ast::helpers::{TypeModifier, type_modifier_marker};

    // each source is a single statement whose annotation/return/value carries
    // exactly one modifier marker at its top level
    for (source, expected) in [
        ("a: literal str\n", TypeModifier::Literal),
        ("a: final int = 1\n", TypeModifier::Final),
        ("a: literal list[*]\n", TypeModifier::Literal),
        ("a: final dict[str, int]\n", TypeModifier::Final),
        // a soft keyword is a name after the modifier like after any other keyword
        ("a: final type[int]\n", TypeModifier::Final),
        ("a: literal match\n", TypeModifier::Literal),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(ann)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single annotated assignment for `{source}`");
        };
        let Some((modifier, inner)) = type_modifier_marker(&ann.annotation) else {
            panic!("expected a type modifier marker in `{source}`");
        };
        assert_eq!(modifier, expected, "wrong modifier in `{source}`");
        assert!(
            type_modifier_marker(inner).is_none(),
            "unexpected nested marker in `{source}`"
        );
    }
}

#[test]
fn basedpython_type_modifier_binds_tighter_than_union() {
    use ruff_python_ast::helpers::type_modifier_marker;

    // `literal str | None` is `(literal str) | None`, not `literal (str | None)`
    let parsed = parse_basedpython_module("a: literal str | None\n");
    let [Stmt::AnnAssign(ann)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single annotated assignment");
    };
    assert!(
        type_modifier_marker(&ann.annotation).is_none(),
        "the modifier must not swallow the whole union"
    );
    let Expr::BinOp(binop) = ann.annotation.as_ref() else {
        panic!("expected a union");
    };
    assert!(type_modifier_marker(&binop.left).is_some());
    assert!(type_modifier_marker(&binop.right).is_none());
}

#[test]
fn basedpython_type_modifier_in_nested_type_positions() {
    struct MarkerFinder<'a> {
        found: &'a mut bool,
    }

    impl ruff_python_ast::visitor::Visitor<'_> for MarkerFinder<'_> {
        fn visit_expr(&mut self, expr: &Expr) {
            if ruff_python_ast::helpers::type_modifier_marker(expr).is_some() {
                *self.found = true;
            }
            ruff_python_ast::visitor::walk_expr(self, expr);
        }
    }

    for source in [
        "def f(x: literal int): ...\n",
        "def f() -> final int: ...\n",
        "def f(*args: literal int): ...\n",
        "def f(**kwargs: final int): ...\n",
        "a: list[literal str]\n",
        "type X = literal str\n",
        "a: {\"k\": literal str}\n",
        "a: {\"k\": int, **: final int}\n",
        "a: {**: literal str}\n",
    ] {
        let parsed = parse_basedpython_module(source);
        let mut found = false;
        ruff_python_ast::visitor::walk_body(
            &mut MarkerFinder { found: &mut found },
            &parsed.syntax().body,
        );
        assert!(found, "expected a type modifier marker in `{source}`");
    }
}

#[test]
fn basedpython_type_modifier_keywords_stay_identifiers() {
    use ruff_python_ast::helpers::type_modifier_marker;

    // a modifier is only read when a *name* follows it, so an ordinary
    // reference to a variable called `literal` or `final` is untouched
    for source in [
        "a: literal\n",
        "a: final[int]\n",
        "a: literal.Alias\n",
        "a: final()\n",
        // `cast` followed by a type is the infix cast operator, so this casts a
        // variable called `literal`
        "a: literal cast int\n",
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::AnnAssign(ann)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single annotated assignment for `{source}`");
        };
        assert!(
            type_modifier_marker(&ann.annotation).is_none(),
            "`{source}` should stay an ordinary reference"
        );
    }
}

#[test]
fn basedpython_type_modifier_not_in_value_position() {
    use ruff_python_ast::helpers::type_modifier_marker;

    // outside a type expression the keywords are ordinary identifiers, so
    // `literal str` there is the syntax error it has always been
    let parsed = parse_basedpython_module("a = literal\n");
    let [Stmt::Assign(assign)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single assignment");
    };
    assert!(type_modifier_marker(&assign.value).is_none());
    assert!(
        !parse_basedpython_module_with_errors("a = literal str\n")
            .errors()
            .is_empty()
    );
}

#[test]
fn basedpython_type_modifier_is_basedpython_only() {
    let has_error = match parse("a: literal str\n", ParseOptions::from(Mode::Module)) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(has_error, "`literal T` should be a .py syntax error");
}

#[test]
fn basedpython_from_export() {
    // `from x export y` parses as a from-import carrying the `is_export`
    // spelling flag; the aliases stay bare (`as y` is what lowering adds)
    for (source, module, level, names) in [
        ("from x export y", Some("x"), 0, vec!["y"]),
        ("from a.b.c export d, e", Some("a.b.c"), 0, vec!["d", "e"]),
        ("from .mod export y", Some("mod"), 1, vec!["y"]),
        // a module *named* `export` is not the keyword
        ("from export export y", Some("export"), 0, vec!["y"]),
        ("lazy from x export y", Some("x"), 0, vec!["y"]),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::ImportFrom(import)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single ImportFrom for `{source}`");
        };
        assert!(import.is_export, "`{source}` should set is_export");
        assert_eq!(import.module.as_deref(), module, "module in `{source}`");
        assert_eq!(import.level, level, "level in `{source}`");
        assert_eq!(
            import
                .names
                .iter()
                .map(|alias| alias.name.as_str())
                .collect::<Vec<_>>(),
            names,
            "names in `{source}`"
        );
        assert!(
            import.names.iter().all(|alias| alias.asname.is_none()),
            "`export` aliases carry no `as` clause in `{source}`"
        );
    }
}

#[test]
fn basedpython_eager_import() {
    for source in [
        "eager import os",
        "eager import os.path as path",
        "eager import a, b",
        "eager from x import y",
        "eager from . import a, b",
        "eager from .mod import (a, b)",
        "eager from x export y",
    ] {
        let parsed = parse_basedpython_module(source);
        match parsed.syntax().body.as_slice() {
            [Stmt::Import(import)] => {
                assert!(import.is_eager, "`{source}` should set is_eager");
                assert!(!import.is_lazy, "`{source}` is not lazy");
                assert_eq!(
                    import.range.start(),
                    TextSize::new(0),
                    "`{source}` starts at `eager`"
                );
            }
            [Stmt::ImportFrom(import)] => {
                assert!(import.is_eager, "`{source}` should set is_eager");
                assert!(!import.is_lazy, "`{source}` is not lazy");
                assert_eq!(
                    import.range.start(),
                    TextSize::new(0),
                    "`{source}` starts at `eager`"
                );
            }
            body => panic!("expected a single import for `{source}`, got {body:?}"),
        }
    }
}

#[test]
fn basedpython_eager_is_still_a_name() {
    // `eager` is a keyword only ahead of `import` or `from`
    for source in [
        "eager = 1",
        "eager\nimport os",
        "import eager",
        "import x as eager",
        "from eager import y",
        "from x import eager",
    ] {
        let parsed = parse_basedpython_module(source);
        assert!(
            parsed.syntax().body.iter().all(|stmt| match stmt {
                Stmt::Import(import) => !import.is_eager,
                Stmt::ImportFrom(import) => !import.is_eager,
                _ => true,
            }),
            "`{source}` has no eager import"
        );
    }
}

#[test]
fn basedpython_eager_and_lazy_do_not_combine() {
    for source in ["eager lazy import os", "lazy eager import os"] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            !parsed.errors().is_empty(),
            "expected a parse error for `{source}`"
        );
    }
}

#[test]
fn basedpython_eager_static_resource_is_an_error() {
    let parsed = parse_basedpython_module_with_errors("eager import \"config.yaml\" as config\n");
    assert!(
        !parsed.errors().is_empty(),
        "a static resource is never deferred, so `eager` is an error on one"
    );
}

#[test]
fn basedpython_eager_import_rejected_in_py() {
    for source in ["eager import os", "eager from x import y"] {
        let parsed = crate::Parser::new(source, ParseOptions::from(Mode::Module))
            .parse()
            .try_into_module()
            .expect("recovers to a module");
        assert!(
            parsed.errors().iter().any(ParseError::is_basedpython_only),
            "expected a BasedPythonOnly error for `{source}`, got {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_from_export_module_less_relative() {
    // a relative import may omit its module, so `export` at the module position
    // is the keyword — unless `import` or a further `.` follows it
    let parsed = parse_basedpython_module("from . export y");
    let [Stmt::ImportFrom(import)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single ImportFrom");
    };
    assert!(import.is_export);
    assert_eq!(import.module, None);
    assert_eq!(import.level, 1);

    for (source, module) in [
        ("from . export import y", "export"),
        ("from .export.sub import y", "export.sub"),
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::ImportFrom(import)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single ImportFrom for `{source}`");
        };
        assert!(!import.is_export, "`{source}` imports a module `export`");
        assert_eq!(import.module.as_deref(), Some(module));
    }
}

#[test]
fn basedpython_from_export_rejects_asname() {
    // `export` binds each name under itself, so a rename (a different name) is a
    // contradiction
    let parsed = parse_basedpython_module_with_errors("from x export a as b");
    assert!(!parsed.errors().is_empty());
}

#[test]
fn basedpython_from_export_star() {
    for source in [
        "from x export *\n",
        "from . export *\n",
        "from ..a export *\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().is_empty(),
            "unexpected parse errors for `{source}`: {:?}",
            parsed.errors()
        );
        let Some(Stmt::ImportFrom(import)) = parsed.syntax().body.first() else {
            panic!("expected a `from` import for `{source}`");
        };
        assert!(import.is_export);
        assert_eq!(import.names[0].name.as_str(), "*");
    }
}

#[test]
fn basedpython_export_is_not_a_declaration_modifier() {
    // a module exports every name it binds that is not `private`, so `export`
    // marks nothing. each place a declaration modifier goes reports it, once
    for source in [
        "export def f(): ...\n",
        "export class A: ...\n",
        "export private def f(): ...\n",
        "private export class A: ...\n",
        "export enum class E:\n    case A\n",
        "export protocol P: ...\n",
        "export let a = 1\n",
        "export a: int = 1\n",
        "export type X = int\n",
        "export private type X = int\n",
        "@foo\nexport def f(): ...\n",
        "export sentinel S\n",
        "export newtype N = int\n",
        "export type def F[X]:\n    return X\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        let messages: Vec<String> = parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect();
        assert_eq!(
            messages,
            [
                "`export` is not a declaration modifier: a module exports every name it binds \
              that is not `private` or `_`-prefixed. drop it, or write `public`"
            ],
            "for `{source}`"
        );
    }
}

#[test]
fn basedpython_export_on_a_class_member_names_the_class_rule() {
    for source in [
        "class A:\n    export def f(self): ...\n",
        "class A:\n    export x: int = 1\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        let messages: Vec<String> = parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect();
        assert_eq!(
            messages,
            [
                "`export` is not a declaration modifier: a class member is public unless it is \
                 `private` or `protected`. drop it, or write `public`"
            ],
            "for `{source}`"
        );
    }
}

#[test]
fn basedpython_from_export_rejected_in_py() {
    // the keyword is `.by`-only; a `.py` file using it collects a
    // `BasedPythonOnly` gate error
    for source in ["from x export y", "from . export y"] {
        let parsed = crate::Parser::new(source, ParseOptions::from(Mode::Module))
            .parse()
            .try_into_module()
            .expect("recovers to a module");
        assert!(
            parsed.errors().iter().any(ParseError::is_basedpython_only),
            "expected a BasedPythonOnly error for `{source}`, got {:?}",
            parsed.errors()
        );
    }
}

#[test]
fn basedpython_let_statement_binds_a_pattern() {
    let parsed = parse_basedpython_module("let Point(x, y) := origin\n");
    let [Stmt::Let(let_stmt)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single let statement");
    };
    assert!(
        matches!(&*let_stmt.pattern, Pattern::MatchClass(_)),
        "the pattern is the one written"
    );
    assert!(
        matches!(&*let_stmt.value, Expr::Name(name) if name.id.as_str() == "origin"),
        "the value is the subject the pattern matches against"
    );
    assert!(let_stmt.orelse.is_empty(), "no `else` block was written");
}

#[test]
fn basedpython_let_statement_takes_an_else_block() {
    let parsed = parse_basedpython_module("let int(n) := v else:\n    return\n");
    let [Stmt::Let(let_stmt)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single let statement");
    };
    assert_eq!(let_stmt.orelse.len(), 1, "the `else` block was parsed");
}

/// A `let` statement is a simple statement until it has an `else` block, so what
/// follows it on the next line is an ordinary statement either way
#[test]
fn basedpython_let_statement_ends_where_it_should() {
    for source in [
        "let int(n) := v\nprint(n)\n",
        "let int(n) := v else:\n    raise ValueError\nprint(n)\n",
    ] {
        let parsed = parse_basedpython_module(source);
        assert_eq!(
            parsed.syntax().body.len(),
            2,
            "expected the `let` and the `print` for `{source}`"
        );
    }
}

#[test]
fn basedpython_let_is_still_an_identifier() {
    // `let` only introduces a destructuring when a complete pattern followed by
    // `:=` parses; the declaration form and the plain name are untouched
    for source in [
        "let = 5\n",
        "let(3)\n",
        "print(let)\n",
        "let x = 1\n",
        "let x: int = 1\n",
    ] {
        let parsed = parse_basedpython_module(source);
        assert!(
            !matches!(parsed.syntax().body.as_slice(), [Stmt::Let(_)]),
            "`let` should not introduce a destructuring in `{source}`"
        );
    }
}

#[test]
fn basedpython_destructuring_binders_carry_a_pattern() {
    let parsed = parse_basedpython_module(
        "for Point(x, y) in points:\n    pass\nwith ctx() as Point(a, b):\n    pass\n",
    );
    let [Stmt::For(for_stmt), Stmt::With(with_stmt)] = parsed.syntax().body.as_slice() else {
        panic!("expected a for and a with statement");
    };
    assert!(for_stmt.pattern.is_some(), "the loop destructures");
    assert!(
        matches!(&*for_stmt.target, Expr::Name(name) if is_destructure_binder(&name.id)),
        "the target is the pattern's binder"
    );
    let [item] = with_stmt.items.as_slice() else {
        panic!("expected a single with item");
    };
    assert!(item.pattern.is_some(), "the item destructures");
    assert!(
        matches!(item.optional_vars.as_deref(), Some(Expr::Name(name)) if is_destructure_binder(&name.id)),
        "the target is the pattern's binder"
    );
}

/// Only a binder that cannot be assigned to is reparsed as a pattern, so every
/// loop and `with` item python accepts keeps its meaning
#[test]
fn basedpython_ordinary_binders_are_untouched() {
    for source in [
        "for x in xs:\n    pass\n",
        "for a, b in pairs:\n    pass\n",
        "for [a, b] in pairs:\n    pass\n",
        "for obj.attr in xs:\n    pass\n",
        "for xs[0] in ys:\n    pass\n",
        "with ctx() as x:\n    pass\n",
        "with ctx() as (a, b):\n    pass\n",
    ] {
        let parsed = parse_basedpython_module(source);
        let carries_pattern = match parsed.syntax().body.as_slice() {
            [Stmt::For(for_stmt)] => for_stmt.pattern.is_some(),
            [Stmt::With(with_stmt)] => with_stmt.items.iter().any(|item| item.pattern.is_some()),
            _ => panic!("expected a single statement for `{source}`"),
        };
        assert!(!carries_pattern, "`{source}` binds a target, not a pattern");
    }
}

#[test]
fn basedpython_parameters_destructure() {
    let parsed = parse_basedpython_module("def f(a: int, Point(x, y): Point): pass\n");
    let [Stmt::FunctionDef(function)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single function");
    };
    let [plain, destructuring] = function.parameters.args.as_slice() else {
        panic!("expected two parameters");
    };
    assert!(
        plain.parameter.pattern.is_none(),
        "an ordinary parameter carries no pattern"
    );
    assert!(
        destructuring.parameter.pattern.is_some(),
        "the second parameter destructures"
    );
    assert!(
        is_destructure_binder(&destructuring.parameter.name.id),
        "its name is the pattern's binder"
    );
}

/// A parameter named with a soft keyword is a name, not a capture pattern
#[test]
fn basedpython_ordinary_parameters_are_untouched() {
    for source in [
        "def f(x: int): pass\n",
        "def f(match: int): pass\n",
        "def f(type, case): pass\n",
        "def f(x: int = 1): pass\n",
        "def f(*args: int, **kwargs: str): pass\n",
    ] {
        let parsed = parse_basedpython_module(source);
        let [Stmt::FunctionDef(function)] = parsed.syntax().body.as_slice() else {
            panic!("expected a single function for `{source}`");
        };
        assert!(
            function
                .parameters
                .iter()
                .map(ruff_python_ast::AnyParameterRef::as_parameter)
                .all(|parameter| parameter.pattern.is_none()),
            "`{source}` names its parameters, it does not match them"
        );
    }
}

#[test]
fn basedpython_destructuring_parameter_needs_an_annotation() {
    let parsed = parse_basedpython_module_with_errors("def f(Point(x, y)): pass\n");
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.to_string().contains("needs an annotation")),
        "expected the missing-annotation error, got {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_and_pattern_binds_tighter_than_or() {
    let parsed = parse_basedpython_module("match v:\n    case A() and B() | C():\n        pass\n");
    let [Stmt::Match(match_stmt)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single match statement");
    };
    let [case] = match_stmt.cases.as_slice() else {
        panic!("expected a single case");
    };
    let Pattern::MatchOr(or_pattern) = &case.pattern else {
        panic!(
            "expected `|` to be the outermost pattern, got {:?}",
            case.pattern
        );
    };
    assert!(
        matches!(or_pattern.patterns.as_slice(), [Pattern::MatchAnd(_), _]),
        "the first alternative is the conjunction"
    );
}

/// `case A(x, *_, y)` — the star marks the positions the pattern does not name,
/// so what follows it counts back from the end of `__match_args__`
#[test]
fn basedpython_class_pattern_takes_a_starred_wildcard() {
    let parsed = parse_basedpython_module("match v:\n    case A(x, *_, y):\n        pass\n");
    let [Stmt::Match(match_stmt)] = parsed.syntax().body.as_slice() else {
        panic!("expected a single match statement");
    };
    let [case] = match_stmt.cases.as_slice() else {
        panic!("expected a single case");
    };
    let Pattern::MatchClass(class_pattern) = &case.pattern else {
        panic!("expected a class pattern, got {:?}", case.pattern);
    };
    let positionals: Vec<_> = class_pattern.arguments.iter_positionals().collect();
    assert!(
        matches!(
            positionals.as_slice(),
            [
                Pattern::MatchAs(_),
                Pattern::MatchStar(star),
                Pattern::MatchAs(_)
            ] if star.name.is_none()
        ),
        "expected the star between the two captures, got {positionals:?}"
    );
}

#[test]
fn basedpython_class_pattern_star_is_basedpython_only() {
    let has_error = match parse(
        "match v:\n    case A(x, *_, y):\n        pass\n",
        ParseOptions::from(Mode::Module),
    ) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(
        has_error,
        "a star in a class pattern should be a .py syntax error"
    );
}

/// there is no sequence behind a class pattern's positions, only the names
/// `__match_args__` lists, so a star there has nothing to bind
#[test]
fn basedpython_class_pattern_star_must_be_the_wildcard() {
    let parsed =
        parse_basedpython_module_with_errors("match v:\n    case A(x, *rest):\n        pass\n");
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.to_string().contains("must be the wildcard `*_`")),
        "expected the named-star error, got {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_class_pattern_takes_only_one_star() {
    let parsed =
        parse_basedpython_module_with_errors("match v:\n    case A(*_, x, *_):\n        pass\n");
    assert!(
        parsed
            .errors()
            .iter()
            .any(|error| error.to_string().contains("Only one starred subpattern")),
        "expected the second-star error, got {:?}",
        parsed.errors()
    );
}

/// the star is a positional subpattern like any other, so it may not follow the
/// keyword ones
#[test]
fn basedpython_class_pattern_star_cannot_follow_a_keyword() {
    let parsed =
        parse_basedpython_module_with_errors("match v:\n    case A(k=1, *_, y):\n        pass\n");
    assert!(
        parsed.errors().iter().any(|error| error
            .to_string()
            .contains("Positional patterns cannot follow keyword patterns")),
        "expected the ordering error, got {:?}",
        parsed.errors()
    );
}

#[test]
fn basedpython_and_pattern_is_basedpython_only() {
    let has_error = match parse(
        "match v:\n    case A() and B():\n        pass\n",
        ParseOptions::from(Mode::Module),
    ) {
        Ok(parsed) => !parsed.errors().is_empty(),
        Err(_) => true,
    };
    assert!(has_error, "an `and` pattern should be a .py syntax error");
}

/// `if let P = v` is how rust spells this, so it is the first thing a reader
/// coming from there types — and the error has to say so rather than fall apart
/// at the `=`
#[test]
fn basedpython_destructuring_let_rejects_plain_equals() {
    for source in [
        "if let Point(x, y) = origin:\n    pass\n",
        "let Point(x, y) = origin\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed
                .errors()
                .iter()
                .any(|error| error.to_string().contains("binds with `:=`, not `=`")),
            "expected the `:=` error for `{source}`, got {:?}",
            parsed.errors()
        );
    }
}

/// a modifier chain in front of `init(...)` reaches the constructor rather than
/// being read as a statement of its own
#[test]
fn basedpython_init_method_takes_a_modifier_chain() {
    let parsed =
        parse_basedpython_module_with_errors("class C:\n    private final init(let a: int)\n");
    assert_eq!(parsed.errors(), &[], "expected a clean parse");

    let Some(Stmt::ClassDef(class)) = parsed.suite().first() else {
        panic!("expected a class, got {:?}", parsed.suite());
    };
    let Some(Stmt::FunctionDef(function)) = class.body.first() else {
        panic!("expected a function, got {:?}", class.body);
    };
    assert_eq!(function.name.as_str(), "__init__");
    let markers: Vec<&str> = function
        .decorator_list
        .iter()
        .filter_map(|decorator| match &decorator.expression {
            Expr::Name(name) => Some(name.id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(markers, ["private", "final", "__init_method__"]);
}

/// every parameter of an `init(...)` becomes a field of the same name, which a
/// pattern has none of
#[test]
fn basedpython_init_method_rejects_a_destructuring_parameter() {
    let parsed = parse_basedpython_module_with_errors("class C:\n    init(Point(x, y): Point)\n");
    assert!(
        parsed.errors().iter().any(|error| {
            error
                .to_string()
                .contains("not valid in an `init(...)` shorthand")
        }),
        "expected the init-shorthand error, got {:?}",
        parsed.errors()
    );
}

/// `some` is taken as a keyword only at the top of a parameter's annotation. written anywhere
/// else in front of a name it is reported once, and what follows it parses as though it were
/// not there
#[test]
fn a_misplaced_some_is_one_error() {
    for (source, parsed_as) in [
        (
            "def f(n: int) -> some int: ...\n",
            "def f(n: int) -> int: ...",
        ),
        (
            "def g(xs: list[some int]): ...\n",
            "def g(xs: list[int]): ...",
        ),
        ("x: some int = 1\n", "x: int = 1"),
        (
            "def h(xs: list[some type[int]]): ...\n",
            "def h(xs: list[type[int]]): ...",
        ),
        ("y = cast(some int?, 1)\n", "y = cast(int?, 1)"),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        let messages: Vec<String> = parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect();
        assert_eq!(
            messages,
            ["`some` is only allowed at the top of a parameter annotation"],
            "{source}"
        );
        let expected = parse_basedpython_module(&format!("{parsed_as}\n"));
        let comparable = |body: &[Stmt]| -> Vec<String> {
            body.iter()
                .map(|stmt| format!("{:?}", ComparableStmt::from(stmt)))
                .collect()
        };
        assert_eq!(
            comparable(&parsed.syntax().body),
            comparable(&expected.syntax().body),
            "{source}"
        );
    }
}

/// at the top of a parameter's annotation `some` takes any type as its bound, not only one
/// that starts with a name
#[test]
fn some_at_the_top_of_an_annotation_takes_any_type() {
    for source in [
        "def f(x: some int): ...\n",
        "def f(x: some type[int]): ...\n",
        "def f(x: some () -> int): ...\n",
        "def f(x: some (int | str)): ...\n",
        "def f(x: some \"Forward\"): ...\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert_eq!(parsed.errors(), &[], "expected a clean parse of `{source}`");
        let Some(Stmt::FunctionDef(function)) = parsed.suite().first() else {
            panic!("expected a function for `{source}`");
        };
        assert!(function.parameters.args[0].parameter.is_some, "{source}");
    }
}

/// a variable named `some` followed by anything that continues an expression is that
/// variable, as it is in python
#[test]
fn a_variable_named_some_is_a_variable() {
    for source in [
        "some(int)\n",
        "some[int]\n",
        "some - 1\n",
        "some cast int\n",
        "x = some\n",
        "def f(some: int) -> None: ...\n",
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        assert!(
            parsed.errors().is_empty(),
            "{source}: {:?}",
            parsed.errors()
        );
    }
}

/// the annotation of `*args` / `**kwargs` is the type of each element, so the parameter's name
/// cannot name the type `some` would open. `some` there is reported once, and the annotation
/// parses as though it were not there
#[test]
fn some_on_a_variadic_parameter_is_one_error() {
    for (source, parsed_as, expected_errors) in [
        ("def f(*xs: some int): ...\n", "def f(*xs: int): ...", 1),
        ("def g(**kw: some int): ...\n", "def g(**kw: int): ...", 1),
        (
            "def h(a: some int, *xs: some str, **kw: some bytes): ...\n",
            "def h(a: some int, *xs: str, **kw: bytes): ...",
            2,
        ),
    ] {
        let parsed = parse_basedpython_module_with_errors(source);
        let messages: Vec<String> = parsed
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect();
        assert_eq!(
            messages,
            vec![
                "`some` is not allowed on a variadic parameter: its annotation is the type of \
                 each element, not of the parameter";
                expected_errors
            ],
            "{source}"
        );
        let expected = parse_basedpython_module(&format!("{parsed_as}\n"));
        let comparable = |body: &[Stmt]| -> Vec<String> {
            body.iter()
                .map(|stmt| format!("{:?}", ComparableStmt::from(stmt)))
                .collect()
        };
        assert_eq!(
            comparable(&parsed.syntax().body),
            comparable(&expected.syntax().body),
            "{source}"
        );
    }
}

/// the declaration `source`, the body of a class, parses to, with the errors reported on it
fn class_body_declaration(source: &str) -> (ruff_python_ast::StmtAnnAssign, Vec<String>) {
    let body = source.replace('\n', "\n    ");
    let parsed = parse_basedpython_module_with_errors(&format!("class A:\n    {body}\n"));
    let errors = parsed
        .errors()
        .iter()
        .map(|error| error.error.to_string())
        .collect();
    let [Stmt::ClassDef(class)] = parsed.suite().as_ref() else {
        panic!(
            "expected one class for `{source}`, got {:?}",
            parsed.suite()
        );
    };
    let [Stmt::AnnAssign(declaration)] = class.body.as_ref() else {
        panic!(
            "expected one declaration for `{source}`, got {:?}",
            class.body
        );
    };
    (declaration.clone(), errors)
}

/// `class let` and `class var` may leave the type to the value, and a `class let` the value
/// too, as `let` and `var` do
#[test]
fn class_variable_declarations_without_a_type() {
    use ruff_python_ast::helpers::{DeclarationMarker, DeclarationMarkerKind, MemberVisibility};

    for (source, kind, visibility, has_value) in [
        (
            "class let l",
            DeclarationMarkerKind::Final,
            MemberVisibility::Public,
            false,
        ),
        (
            "class let l;",
            DeclarationMarkerKind::Final,
            MemberVisibility::Public,
            false,
        ),
        (
            "class let type",
            DeclarationMarkerKind::Final,
            MemberVisibility::Public,
            false,
        ),
        (
            "class let l = 1",
            DeclarationMarkerKind::Final,
            MemberVisibility::Public,
            true,
        ),
        (
            "class var l = 1",
            DeclarationMarkerKind::ClassVar,
            MemberVisibility::Public,
            true,
        ),
        (
            "private class let l",
            DeclarationMarkerKind::Final,
            MemberVisibility::Private,
            false,
        ),
        (
            "protected class var l = 1",
            DeclarationMarkerKind::ClassVar,
            MemberVisibility::Protected,
            true,
        ),
    ] {
        let (declaration, errors) = class_body_declaration(source);
        assert_eq!(errors, [""; 0], "{source}");
        assert_eq!(
            DeclarationMarker::of(&declaration.annotation),
            Some((DeclarationMarker::new(kind, visibility), None)),
            "{source}"
        );
        assert_eq!(declaration.value.is_some(), has_value, "{source}");
    }
}

/// a `class var` with neither a type nor a value declares nothing, as a bare `var` does
#[test]
fn a_bare_class_var_is_rejected() {
    let (_, errors) = class_body_declaration("class var x");
    assert_eq!(
        errors,
        ["`class var` declaration requires a type or an initializer"]
    );
}

/// a second modifier after the binding keyword is one error, whatever the declaration goes on
/// to say, and the declaration under it is still read
#[test]
fn a_class_variable_takes_no_modifier_after_its_binding_keyword() {
    for source in [
        "class let final x: int",
        "class let final x = 1",
        "class let final x",
        "class let match final x: int",
        "class var private x: int = 1",
    ] {
        let (declaration, errors) = class_body_declaration(source);
        assert_eq!(errors.len(), 1, "{source}: {errors:?}");
        assert!(
            errors[0].contains("takes no other modifier"),
            "{source}: {errors:?}"
        );
        let Expr::Name(target) = declaration.target.as_ref() else {
            panic!("expected a name target for `{source}`");
        };
        assert_eq!(target.id.as_str(), "x", "{source}");
    }
}

/// a declaration ends where any other simple statement does, whether or not it has a value
#[test]
fn a_declaration_needs_a_separator_before_the_next_statement() {
    for declaration in [
        "class let x 1",
        "class let x (y)",
        "class let x = 1 2",
        "class let x: int = 1 2",
        "class var x = 1 y: int = 3",
        "class x = 1 2",
        "let x = 1 2",
        "private x = 1 2",
    ] {
        let source = format!("class A:\n    {declaration}\n");
        let errors = parse_basedpython_module_with_errors(&source)
            .errors()
            .iter()
            .map(|error| error.error.to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            errors,
            ["Simple statements must be separated by newlines or semicolons"],
            "{declaration}"
        );
    }
}

/// a modifier before `async` applies to the function after it, so anything else there is reported
#[test]
fn a_modifier_before_async_needs_a_function() {
    for statement in [
        "private async",
        "private async let x",
        "private async for x in y: ...",
        "private class async let x",
        "@foo\n    private async",
        "@foo\n    private class async x",
    ] {
        let source = format!("class A:\n    {statement}\n");
        let parsed = parse_basedpython_module_with_errors(&source);
        assert!(!parsed.errors().is_empty(), "{statement}");
    }
}

/// whatever follows `class let` / `class var`, in a class or outside one, in a basedpython file
/// or a python one, with a decorator above it or without, parses without panicking
#[test]
fn a_class_variable_declaration_never_panics() {
    for keyword in [
        "let",
        "var",
        "private let",
        "final var",
        "let let",
        "var type",
        "async let",
        "async",
    ] {
        for tail in [
            "",
            " x",
            " x y",
            " x y z:",
            " x:",
            " x =",
            " x: int =",
            " x()",
            " x.y",
            " x[0]",
            " x, y",
            " x;",
            " x; y",
            " x += 1",
            " match",
            " match x:",
            " (x)",
            " 1",
            " def f",
        ] {
            for prefix in ["", "private ", "final ", "@foo\n", "@foo\nprivate "] {
                for in_class in [true, false] {
                    let declaration = format!("{prefix}class {keyword}{tail}");
                    let source = if in_class {
                        format!("class A:\n    {}\n", declaration.replace('\n', "\n    "))
                    } else {
                        declaration
                    };
                    for is_basedpython in [true, false] {
                        let _ = parse(
                            &source,
                            ParseOptions::from(Mode::Module).with_basedpython(is_basedpython),
                        );
                    }
                }
            }
        }
    }
}

/// a decorator above a class variable is read as one above any other binding, rather than as
/// the decorator of a class named by the binding keyword
#[test]
fn a_decorator_is_carried_by_a_class_variable() {
    for source in [
        "@foo\nclass let x: int = 1",
        "@foo\nclass var x: int = 1",
        "@foo\nprivate class let x: int = 1",
        "@foo\nprotected class var x: int = 1",
        "@foo\n# why\nclass var x: int = 1",
    ] {
        let (declaration, errors) = class_body_declaration(source);
        assert_eq!(errors, [""; 0], "{source}");
        assert_eq!(declaration.decorator_list.len(), 1, "{source}");
        assert!(declaration.value.is_some(), "{source}");
    }
}

/// a class variable that states no type, or binds no value, gives a decorator as little to
/// annotate as any other binding that does not
#[test]
fn a_decorated_class_variable_needs_a_type_and_a_value() {
    for (source, message) in [
        (
            "@foo\nclass x = 1",
            "a decorator on a binding annotates its type, so the binding needs one",
        ),
        (
            "@foo\nprivate class x = 1",
            "a decorator on a binding annotates its type, so the binding needs one",
        ),
        (
            "@foo\nclass let x = 1",
            "a decorator on a binding annotates its type, so the binding needs one",
        ),
        (
            "@foo\nclass let x: int",
            "a declaration with no value binds nothing for a decorator to annotate",
        ),
        (
            "@foo\nclass let x",
            "a declaration with no value binds nothing for a decorator to annotate",
        ),
    ] {
        let (_, errors) = class_body_declaration(source);
        assert_eq!(errors, [message], "{source}");
    }
}

/// a `\` between two modifiers joins their lines, and is no modifier itself
#[test]
fn modifiers_on_lines_of_their_own_are_read_as_on_one() {
    use ruff_python_ast::helpers::DeclarationMarker;

    for keywords in [
        &["private", "class", "let"][..],
        &["private", "class"],
        &["protected", "class", "var"],
        &["private", "let"],
        &["final", "protected"],
    ] {
        let marker = |separator: &str| {
            let (declaration, errors) =
                class_body_declaration(&format!("{}{separator}x = 1", keywords.join(separator)));
            assert!(errors.is_empty(), "{keywords:?}: {errors:?}");
            DeclarationMarker::of(&declaration.annotation).map(|(marker, _)| marker)
        };
        let on_one_line = marker(" ");
        assert!(on_one_line.is_some(), "{keywords:?}");
        assert_eq!(marker(" \\\n"), on_one_line, "{keywords:?}");
        assert_eq!(marker("\\\n"), on_one_line, "{keywords:?}");
    }
}

/// `class` followed by two names is a declaration whose binding keyword is not one, under a
/// decorator or a modifier as well as without either
#[test]
fn an_unknown_class_binding_keyword_is_reported() {
    for prefix in ["", "@foo\n    ", "private ", "@foo\n    private "] {
        for keyword in ["static", "match", "type"] {
            let source = format!("class A:\n    {prefix}class {keyword} x: int = 1\n");
            let parsed = parse_basedpython_module_with_errors(&source);
            let expected = format!("`{keyword}` is not a binding keyword");
            assert!(
                parsed
                    .errors()
                    .iter()
                    .any(|error| error.error.to_string().contains(&expected)),
                "{source}: {:?}",
                parsed.errors()
            );
        }
    }
}

/// a class may still be named `let` or `var`
#[test]
fn a_decorated_class_named_by_a_binding_keyword_is_a_class() {
    for source in [
        "@foo\nclass let(int):\n    pass\n",
        "@foo\nprivate class let(int):\n    pass\n",
        "@foo\nprivate class var:\n    pass\n",
    ] {
        let parsed = parse_basedpython_module(source);
        assert!(
            matches!(parsed.suite().as_ref(), [Stmt::ClassDef(_)]),
            "{source}: {:?}",
            parsed.suite()
        );
    }
}

/// a modifier with nothing to say on an `init(...)` parameter is reported on the keyword
#[test]
fn a_meaningless_init_parameter_modifier_is_reported() {
    for (parameter, keyword, message) in [
        (
            "private a: int",
            "private",
            "a visibility keyword on `init` parameter `a` requires `let` or `var`",
        ),
        (
            "*protected a: int",
            "protected",
            "a visibility keyword on `init` parameter `a` requires `let` or `var`",
        ),
        (
            "*, public a: int = 1",
            "public",
            "a visibility keyword on `init` parameter `a` requires `let` or `var`",
        ),
        (
            "private public let a: int",
            "public",
            "`init` parameter `a` cannot be both `private` and `public`",
        ),
        (
            "final let a: int",
            "final",
            "`final` is not a valid modifier on an `init` parameter",
        ),
        (
            "context a: int",
            "context",
            "`context` is not a valid modifier on an `init` parameter",
        ),
        (
            "let var a: int",
            "var",
            "`init` parameter `a` cannot be both `let` and `var`",
        ),
        (
            "private protected let a: int",
            "protected",
            "`init` parameter `a` cannot be both `private` and `protected`",
        ),
        (
            "let let a: int",
            "let",
            "`let` is repeated on parameter `a`",
        ),
        (
            "private private let a: int",
            "private",
            "`private` is repeated on parameter `a`",
        ),
        (
            "once local once a: () -> None",
            "once",
            "`once` is repeated on parameter `a`",
        ),
    ] {
        let source = format!("class A:\n    init({parameter})\n");
        let parsed = parse_basedpython_module_with_errors(&source);
        let errors: Vec<(String, &str)> = parsed
            .errors()
            .iter()
            .map(|error| (error.error.to_string(), &source[error.location]))
            .collect();
        assert_eq!(errors, [(message.to_string(), keyword)], "{source}");
    }
}

/// a parameter of anything but `init(...)` takes `local`, `once` and `context`, and each other
/// modifier keyword is reported wherever a parameter list can be written
#[test]
fn a_meaningless_parameter_modifier_is_reported() {
    let attribute = |keyword: &str| {
        format!("`{keyword}` declares an attribute, which only an `init` parameter does")
    };
    let invalid = |keyword: &str| format!("`{keyword}` is not a valid modifier on a parameter");
    for (parameter, expected) in [
        ("let a", vec![("let", attribute("let"))]),
        ("*var a", vec![("var", attribute("var"))]),
        ("**private a", vec![("private", attribute("private"))]),
        ("b, /, public a", vec![("public", attribute("public"))]),
        (
            "*, protected a",
            vec![("protected", attribute("protected"))],
        ),
        ("final a", vec![("final", invalid("final"))]),
        ("static local a", vec![("static", invalid("static"))]),
        (
            "private let a",
            vec![("private", attribute("private")), ("let", attribute("let"))],
        ),
        (
            "local local a",
            vec![("local", "`local` is repeated on parameter `a`".to_string())],
        ),
    ] {
        for source in [
            format!("def f({parameter}): ...\n"),
            format!("class A:\n    def __init__(self, {parameter}): ...\n"),
            format!("f = def ({parameter}):\n    pass\n"),
            format!("f = lambda {parameter}: 1\n"),
            format!("f = lambda ({parameter}): 1\n"),
        ] {
            let parsed = parse_basedpython_module_with_errors(&source);
            let errors: Vec<(&str, String)> = parsed
                .errors()
                .iter()
                .map(|error| (&source[error.location], error.error.to_string()))
                .collect();
            assert_eq!(errors, expected, "{source}");
        }
    }
}

/// `local` and `once` on every kind of parameter, in either order, with a comment among them
#[test]
fn lifetime_modifiers_are_accepted_on_every_parameter() {
    for parameters in [
        "local a, /, once b, *local c, local once d, **once e",
        "*, once local a",
        "context local a",
        "* # rest\n    local # borrowed\n    a",
    ] {
        parse_basedpython_module(&format!("def f({parameters}): ...\n"));
    }
}

/// the modifiers an `init(...)` parameter does take, with a comment among them
#[test]
fn init_parameter_modifiers_that_mean_something_are_accepted() {
    for parameter in [
        "let a: int",
        "private let a: int",
        "var protected a: int",
        "public var local a: int",
        "*private let a: int",
        "once a: () -> None",
        "private let # final\n    a: int",
    ] {
        parse_basedpython_module(&format!("class A:\n    init({parameter})\n"));
    }
}

#[test]
fn parameter_lists_take_every_parameter_a_def_does() {
    for source in [
        "x: (a: int, **P) -> int\n",
        "x: (a: int, **P[int])\n",
        "x: (*args: *)\n",
        "x: (*args: (*Ts))\n",
        "x: (*: *dynamic, **: **dynamic) -> int\n",
        "x: {\"a\": int, **: **dynamic}\n",
        "var t: (*dynamic) = (1, 2)\n",
        "x: A[*=int, foo=str, **=bool]\n",
        "x: A[*=*Ts, **=**P]\n",
    ] {
        assert_eq!(basedpython_errors(source), Vec::<String>::new(), "{source}");
    }
}

#[test]
fn a_keyword_unpack_names_what_it_unpacks() {
    assert!(!basedpython_errors("x: (a: int, **)\n").is_empty());
}

#[test]
fn a_run_comes_before_the_named_arguments() {
    let errors = basedpython_errors("x: A[foo=int, *=str]\n");
    assert!(
        matches!(
            errors.as_slice(),
            [error] if error.starts_with(
                "`*=` stands for positional arguments, so it must come before every named argument"
            )
        ),
        "{errors:?}"
    );
}
