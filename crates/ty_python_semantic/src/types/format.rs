//! checking the formatting of a value — the `__format__` call an f-string
//! replacement field makes, and whether the result is worth printing
//!
//! an f-string field is a call: `f"{value:>10}"` runs
//! `type(value).__format__(value, ">10")`, after the conversion (`!r`, `!s`,
//! `!a`) has had its turn. checking the field is therefore checking that call,
//! and the format spec is just its argument
//!
//! on top of that, the spec's *content* means something when — and only when —
//! the `__format__` being called is one of the four standard implementations,
//! which is what [`format_target`] establishes. `datetime.__format__` reads the
//! same string as strftime codes, so applying the mini-language to it would
//! invent errors

use ruff_db::source::source_text;
use ruff_python_ast as ast;
use ruff_python_ast::str::span_as_written;
use ruff_python_literal::format::{FormatSpec, FormatSpecError};
use ruff_python_literal::mini_language::{FormatSpecViolation, FormatTarget};
use ruff_python_literal::strftime::{self, DirectiveKind};
use ruff_text_size::{Ranged, TextRange, TextSize};

use crate::types::ProgramEnvironment;
use crate::types::class::{ClassLiteral, ClassType};
use crate::types::class_base::ClassBase;
use crate::types::context::InferContext;
use crate::types::diagnostic::{IMPLICIT_OBJECT_REPR, INVALID_FORMAT_SPEC};
use crate::types::function::KnownFunction;
use crate::types::{CallArguments, KnownClass, MemberLookupPolicy, Type, TypeContext};
use crate::{AnalysisSettings, Db};

/// what a site asks a value for, and so which dunders can answer it
///
/// the fallbacks run one way only: `object.__str__` calls `__repr__`, and
/// `object.__format__` calls `str`, but nothing falls back to `__str__`. so a
/// class with a `__str__` and no `__repr__` still prints an address from
/// `repr(x)`
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Rendering {
    /// `repr(x)`, `ascii(x)`, `f"{x!r}"`, `f"{x!a}"`
    Repr,
    /// `str(x)`, `print(x)`, `f"{x!s}"`
    Str,
    /// `format(x)`, `f"{x}"`
    Format,
}

impl Rendering {
    /// the dunders consulted, in the order the fallback chain reaches them
    fn dunders(self) -> &'static [&'static str] {
        match self {
            Rendering::Repr => &["__repr__"],
            Rendering::Str => &["__str__", "__repr__"],
            Rendering::Format => &["__format__", "__str__", "__repr__"],
        }
    }

    /// the dunders listed as prose — "`__str__` or `__repr__`"
    fn dunder_list(self) -> String {
        let quoted: Vec<String> = self
            .dunders()
            .iter()
            .map(|dunder| format!("`{dunder}`"))
            .collect();
        match quoted.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
            None => String::new(),
        }
    }
}

/// the language a format spec is written in, which is decided by the
/// `__format__` that reads it
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum SpecLanguage {
    /// `str`, `int`, `float` and `complex` read the format specification
    /// mini-language
    MiniLanguage(FormatTarget),
    /// `date`, `time` and `datetime` hand the spec to `strftime`
    Strftime,
}

/// which language `ty`'s `__format__` reads its spec in, if it is one we know
///
/// this is decided by the class that *owns* `__format__`, not by the class of
/// the value: a subclass of `int` that adds no `__format__` of its own still
/// formats by `int`'s rules
pub fn spec_language<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<SpecLanguage> {
    let owner = owner_of(
        db,
        env,
        ty.erase_restriction(db).nominal_class(db, env)?,
        "__format__",
    )?;
    let literal = owner.class_literal(db);
    if is_named(db, literal, STRFTIME_OWNERS) {
        return Some(SpecLanguage::Strftime);
    }
    match literal.known(db)? {
        KnownClass::Str => Some(SpecLanguage::MiniLanguage(FormatTarget::Str)),
        KnownClass::Int | KnownClass::Bool => Some(SpecLanguage::MiniLanguage(FormatTarget::Int)),
        KnownClass::Float => Some(SpecLanguage::MiniLanguage(FormatTarget::Float)),
        KnownClass::Complex => Some(SpecLanguage::MiniLanguage(FormatTarget::Complex)),
        _ => None,
    }
}

/// the classes whose `__format__` hands the spec to `strftime`
///
/// `datetime` inherits `date`'s, so matching the owner covers all three
const STRFTIME_OWNERS: &[&str] = &["datetime.date", "datetime.time"];

/// which mini-language target formats `ty`, when that is the language it reads
pub fn format_target<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<FormatTarget> {
    match spec_language(db, env, ty)? {
        SpecLanguage::MiniLanguage(target) => Some(target),
        SpecLanguage::Strftime => None,
    }
}

/// the class in `class`'s MRO that defines `name` itself
fn owner_of<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: ClassType<'db>,
    name: &str,
) -> Option<ClassType<'db>> {
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .find(|base| !base.own_class_member(db, env, None, name).is_undefined())
}

/// the format spec written in a replacement field
struct WrittenSpec<'ast> {
    /// the spec text, when every part of it is literal. a spec containing a
    /// nested replacement field (`f"{v:{width}}"`) is only known at runtime
    literal: Option<&'ast str>,
    /// the range the spec occupies, for reporting
    range: TextRange,
}

impl<'ast> WrittenSpec<'ast> {
    /// read the spec off a replacement field. a field with no spec at all has
    /// the empty spec, which is the one every type accepts
    fn of(element: &'ast ast::InterpolatedElement) -> Self {
        let Some(spec) = &element.format_spec else {
            // an empty range just past the expression, so a report about the
            // absent spec still points somewhere sensible
            let at = element.expression.range().end();
            return Self {
                literal: Some(""),
                range: TextRange::empty(at),
            };
        };
        // adjacent literal runs are merged, so a spec that is entirely literal
        // is exactly one element — anything else holds a replacement field
        let literal = match &*spec.elements {
            [] => Some(""),
            [ast::InterpolatedStringElement::Literal(only)] => Some(&*only.value),
            _ => None,
        };
        Self {
            literal,
            range: spec.range(),
        }
    }

    /// the type the spec argument has at the `__format__` call
    fn argument_type<'db>(&self, db: &'db dyn Db, env: &ProgramEnvironment<'db>) -> Type<'db> {
        match self.literal {
            Some(literal) => Type::string_literal(db, literal),
            None => KnownClass::Str.to_instance(db, env),
        }
    }

    /// the range of `span`, which is relative to the start of the spec text, or of the whole
    /// spec when it does not hold that text as it is written
    fn span(&self, context: &InferContext<'_, '_>, span: &std::ops::Range<usize>) -> TextRange {
        let source = source_text(context.db(), context.file());
        self.literal
            .and_then(|literal| span_as_written(&source[self.range], literal, span))
            .and_then(|span| {
                let start = TextSize::try_from(span.start).ok()?;
                let end = TextSize::try_from(span.end).ok()?;
                Some(TextRange::new(start, end) + self.range.start())
            })
            .unwrap_or(self.range)
    }
}

/// check one replacement field of an f-string
///
/// `value_ty` is the type of the expression before the conversion is applied
pub(crate) fn check_interpolation<'db>(
    context: &InferContext<'db, '_>,
    element: &ast::InterpolatedElement,
    value_ty: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    // a use-site modifier says nothing about how the value renders: `A()` is
    // inferred as `final A`, and it is `A` that has or lacks a `__format__`
    let value_ty = value_ty.erase_restriction(db);
    let formatted = converted(db, env, value_ty, element.conversion);
    let spec = WrittenSpec::of(element);

    // the conversion does not excuse the value — `!r` is a request for the very
    // repr that has nothing to say — but it does decide which dunder is asked
    let rendering = match element.conversion {
        ast::ConversionFlag::Str => Rendering::Str,
        ast::ConversionFlag::Repr | ast::ConversionFlag::Ascii => Rendering::Repr,
        // `f"{x=}"` writes the expression and then `repr(x)`. a spec of its own
        // switches it back to `format`, and a conversion above wins outright
        ast::ConversionFlag::None
            if element.debug_text.is_some() && element.format_spec.is_none() =>
        {
            Rendering::Repr
        }
        ast::ConversionFlag::None => Rendering::Format,
    };
    check_implicit_object_repr(context, element.expression.range(), value_ty, rendering);

    // the empty spec is the one every type accepts by construction:
    // `object.__format__` takes it, and an override can only widen from there.
    // a call that fails on `""` is this checker failing to resolve it — a
    // typevar, a union it cannot see through — not the program being wrong. an
    // override that really does refuse `""` is reported as a bad override
    if spec.literal != Some("")
        && formatted
            .try_call_dunder(
                db,
                env,
                "__format__",
                CallArguments::positional([spec.argument_type(db, env)]),
                TypeContext::default(),
            )
            .is_err()
    {
        report_rejected_spec(context, &spec, formatted);
        return;
    }

    check_spec_content(context, &spec, formatted);
}

/// a builtin that turns a value into text
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum Stringifying {
    /// `str(x)` renders, but `str(buffer, encoding)` decodes and never asks the
    /// value how it looks
    Str,
    Repr,
    Ascii,
    Format,
    Print,
}

impl Stringifying {
    /// which of the stringifying builtins `callable_ty` is, if any
    pub(crate) fn of<'db>(db: &'db dyn Db, callable_ty: Type<'db>) -> Option<Self> {
        if let Some(class) = callable_ty.as_class_literal()
            && class.known(db) == Some(KnownClass::Str)
        {
            return Some(Stringifying::Str);
        }
        match callable_ty.as_function_literal()?.known(db)? {
            KnownFunction::Repr => Some(Stringifying::Repr),
            KnownFunction::Ascii => Some(Stringifying::Ascii),
            KnownFunction::Format => Some(Stringifying::Format),
            KnownFunction::Print => Some(Stringifying::Print),
            _ => None,
        }
    }

    /// what this builtin asks the value for
    fn rendering(self) -> Rendering {
        match self {
            // `ascii` is `repr` with the non-ascii escaped, so it asks the same
            Stringifying::Repr | Stringifying::Ascii => Rendering::Repr,
            Stringifying::Str | Stringifying::Print => Rendering::Str,
            Stringifying::Format => Rendering::Format,
        }
    }

    /// the arguments whose rendering ends up in the output
    fn rendered(self, arguments: &ast::Arguments) -> &[ast::Expr] {
        let positional = arguments
            .args
            .iter()
            .position(ast::Expr::is_starred_expr)
            // a starred argument hides how many values there are, so only the
            // ones written out are checked
            .map_or(&arguments.args[..], |starred| &arguments.args[..starred]);
        match self {
            Stringifying::Print => positional,
            // `str(buffer, "utf-8")` is the decoding overload — a different
            // function that happens to share a name, and no `__str__` runs
            Stringifying::Str if positional.len() != 1 || !arguments.keywords.is_empty() => &[],
            _ => &positional[..positional.len().min(1)],
        }
    }
}

/// check a call to one of the builtins that renders a value as text
pub(crate) fn check_stringifying_call<'db>(
    context: &InferContext<'db, '_>,
    stringifying: Stringifying,
    arguments: &ast::Arguments,
    argument_type: impl Fn(&ast::Expr) -> Option<Type<'db>>,
) {
    for argument in stringifying.rendered(arguments) {
        if let Some(ty) = argument_type(argument) {
            check_implicit_object_repr(
                context,
                argument.range(),
                ty.erase_restriction(context.db()),
                stringifying.rendering(),
            );
        }
    }
}

/// the type that reaches `__format__`, once the conversion has run
///
/// every conversion produces a `str`, so the spec is read by `str.__format__`
/// rather than by the value's own
fn converted<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    value_ty: Type<'db>,
    conversion: ast::ConversionFlag,
) -> Type<'db> {
    match conversion {
        ast::ConversionFlag::None => value_ty,
        ast::ConversionFlag::Str => value_ty.str(db, env),
        ast::ConversionFlag::Repr => value_ty.repr(db, env),
        // `ascii` is `repr` with the non-ascii escaped, which cannot be read
        // off the type
        ast::ConversionFlag::Ascii => KnownClass::Str.to_instance(db, env),
    }
}

/// the spec is not one this type's `__format__` accepts at all
fn report_rejected_spec<'db>(
    context: &InferContext<'db, '_>,
    spec: &WrittenSpec<'_>,
    formatted: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    // the rejection may be nothing but a stub's silence, which settles nothing
    if inherits_object_format(db, env, formatted)
        && !declares_what_it_implements(db, env, formatted)
    {
        return;
    }
    let Some(builder) = context.report_lint(&INVALID_FORMAT_SPEC, spec.range) else {
        return;
    };
    let written = spec.literal.unwrap_or_default();
    let mut diagnostic = builder.into_diagnostic(format_args!(
        "`{written}` is not a valid format spec for `{}`",
        formatted.display(db, env)
    ));
    // the overwhelmingly common cause is a class that never opted in
    if inherits_object_format(db, env, formatted) {
        diagnostic.info(format_args!(
            "`{}` inherits `object.__format__`, which accepts only the empty spec",
            formatted.display(db, env)
        ));
        diagnostic.help("define `__format__` to give the class a format spec of its own");
    }
}

/// whether a class declaring no `__format__` can be read as having none
///
/// the vendored typeshed is ours — patched, and covered by the tests that run
/// over it — so a stdlib class that takes a spec declares `__format__` there.
/// every other stub was written against an `object.__format__` that accepted
/// any `str`, which gave nobody a reason to declare one: numpy's `generic`
/// implements the whole mini-language and its stub never mentions `__format__`.
/// silence outside the vendored typeshed is therefore not a rejection
///
/// (`implicit-object-repr` distrusts even the vendored stubs, because typeshed
/// omits `__str__` and `__repr__` wholesale and we have not patched that)
fn declares_what_it_implements<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    let Some(class) = ty.nominal_class(db, env) else {
        return false;
    };
    class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .take_while(|base| base.class_literal(db).known(db) != Some(KnownClass::Object))
        .all(|base| {
            let file = base.class_literal(db).file(db);
            !file.is_stub(db) || file.path(db).is_vendored_path()
        })
}

/// whether the `__format__` that would be called is `object`'s own
fn inherits_object_format<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> bool {
    ty.nominal_class(db, env)
        .and_then(|class| owner_of(db, env, class, "__format__"))
        .is_some_and(|owner| owner.class_literal(db).known(db) == Some(KnownClass::Object))
}

/// check the spec's content against the rules of the implementation reading it
fn check_spec_content<'db>(
    context: &InferContext<'db, '_>,
    spec: &WrittenSpec<'_>,
    formatted: Type<'db>,
) {
    let env = context.program_environment();
    let db = context.db();
    let (Some(written), Some(language)) = (spec.literal, spec_language(db, env, formatted)) else {
        return;
    };
    let target = match language {
        SpecLanguage::MiniLanguage(target) => target,
        SpecLanguage::Strftime => return check_strftime(context, spec, written),
    };
    let (parsed, spans) = match FormatSpec::parse_spanned(written) {
        Ok(parsed) => parsed,
        Err(error) => {
            report_malformed_spec(context, spec, &error);
            return;
        }
    };
    // a spec built at runtime says nothing statically
    let FormatSpec::Static(parsed) = parsed else {
        return;
    };
    let Err(violation) = parsed.validate(target) else {
        return;
    };
    let at = spans
        .component(violation.component())
        .map_or(spec.range, |span| spec.span(context, span));
    let Some(builder) = context.report_lint(&INVALID_FORMAT_SPEC, at) else {
        return;
    };
    let mut diagnostic = builder.into_diagnostic(violation.describe(target));
    // when the presentation type is the problem, saying what would work is
    // more use than saying again what did not
    if matches!(violation, FormatSpecViolation::UnknownType(_)) {
        let accepted = target
            .presentation_types()
            .iter()
            .map(|(presentation, ..)| format!("`{presentation}`"))
            .collect::<Vec<_>>()
            .join(", ");
        diagnostic.info(format_args!("`{}` accepts {accepted}", target.type_name()));
    }
}

/// report the strftime directives no platform renders
///
/// an unrecognised directive does not raise — `strftime` writes it through and
/// the output is quietly wrong — so this is the only thing that catches it. a
/// directive that merely is not portable is left alone; plenty of code uses
/// `%-d` deliberately
fn check_strftime(context: &InferContext<'_, '_>, spec: &WrittenSpec<'_>, written: &str) {
    for directive in strftime::directives(written) {
        let message = match directive.kind {
            DirectiveKind::Unknown => format!(
                "`{}` is not a directive `strftime` renders",
                &written[directive.span.clone()]
            ),
            DirectiveKind::Dangling => "a `%` with no directive after it".to_string(),
            DirectiveKind::Portable | DirectiveKind::Platform | DirectiveKind::Escape => continue,
        };
        let Some(builder) =
            context.report_lint(&INVALID_FORMAT_SPEC, spec.span(context, &directive.span))
        else {
            continue;
        };
        let mut diagnostic = builder.into_diagnostic(message);
        diagnostic.info("it is written through as-is, so the output holds the text itself");
        if directive.kind == DirectiveKind::Dangling {
            diagnostic.help("write `%%` for a literal `%`");
        }
    }
}

/// the spec is not even a well-formed one
fn report_malformed_spec(
    context: &InferContext<'_, '_>,
    spec: &WrittenSpec<'_>,
    error: &FormatSpecError,
) {
    let Some(builder) = context.report_lint(&INVALID_FORMAT_SPEC, spec.range) else {
        return;
    };
    let written = spec.literal.unwrap_or_default();
    let mut diagnostic =
        builder.into_diagnostic(format_args!("`{written}` is not a valid format spec"));
    if let Some(detail) = malformed_detail(error) {
        diagnostic.info(detail);
    }
}

fn malformed_detail(error: &FormatSpecError) -> Option<String> {
    match error {
        FormatSpecError::InvalidFormatType(found) => {
            Some(format!("`{found}` is not a presentation type"))
        }
        FormatSpecError::DecimalDigitsTooMany => Some("the width has too many digits".to_string()),
        FormatSpecError::PrecisionTooBig => Some("the precision is too large".to_string()),
        FormatSpecError::PlaceholderRecursionExceeded | FormatSpecError::InvalidPlaceholder(_) => {
            Some("a replacement field inside a spec cannot hold another one".to_string())
        }
        _ => None,
    }
}

/// warn when a value is rendered by `object`'s own `__repr__`, whose output is
/// the class name and an address
///
/// only a class written in source can be judged: a stub omits `__str__` and
/// `__repr__` whether or not the runtime class has them — `int` declares
/// neither and still prints as a number — so a class from a stub anywhere in
/// the MRO makes the answer unknowable and nothing is reported
fn check_implicit_object_repr<'db>(
    context: &InferContext<'db, '_>,
    at: TextRange,
    value_ty: Type<'db>,
    rendering: Rendering,
) {
    let env = context.program_environment();
    let db = context.db();
    // a stub describes an interface and never runs, so no rendering of it
    // reaches anyone
    if context.file().is_stub(db) {
        return;
    }
    let settings = db.analysis_settings(context.file());
    let Some(class) = unrendered_class(db, env, settings, value_ty, rendering) else {
        return;
    };
    let Some(builder) = context.report_lint(&IMPLICIT_OBJECT_REPR, at) else {
        return;
    };
    let dunders = rendering.dunder_list();
    // the class is named rather than the value, because it is the class that
    // is missing something — `print(some_function)` is about `FunctionType`
    let named = Type::instance(db, env, class).display(db, env).to_string();
    let mut diagnostic =
        builder.into_diagnostic(format_args!("`{named}` has no {dunders} of its own"));
    diagnostic.info(
        "nothing in its hierarchy defines one, so the output is the interpreter's default, \
         which identifies the class rather than the value",
    );
    // a stub class is not one the author can add a dunder to
    if !class.class_literal(db).file(db).is_stub(db) {
        diagnostic.help(format_args!("define {dunders} on `{named}`"));
    }
}

/// the class a value has at runtime
///
/// most values are instances, and their own class is the answer. a value that
/// *is* a class or a function is an instance of its meta type — `type` and
/// `types.FunctionType` — which is what decides how it prints
fn runtime_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
) -> Option<ClassType<'db>> {
    ty.nominal_class(db, env)
        .or_else(|| ty.to_meta_type(db, env).to_class_type(db))
}

/// whether `class` is one of the configured class names
///
/// a name is qualified (`types.FunctionType`); a class in `builtins` may also
/// be spelled bare, matching how the other class-list options read
fn is_named<'db>(
    db: &'db dyn Db,
    class: ClassLiteral<'db>,
    names: impl IntoIterator<Item: AsRef<str>>,
) -> bool {
    let names: Vec<_> = names.into_iter().collect();
    if names.is_empty() {
        return false;
    }
    let qualified = class.qualified_name(db).to_string();
    let matches = |name: &str| names.iter().any(|entry| entry.as_ref() == name);
    matches(&qualified) || qualified.strip_prefix("builtins.").is_some_and(matches)
}

/// the class of `ty` when nothing in its hierarchy answers `rendering`, and so
/// the value renders by whatever default the interpreter has
fn unrendered_class<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    settings: &AnalysisSettings,
    ty: Type<'db>,
    rendering: Rendering,
) -> Option<ClassType<'db>> {
    // `A()` is inferred as `final A`; it is `A` that has or lacks a rendering
    let ty = ty.erase_restriction(db);
    let class = runtime_class(db, env, ty)?;
    // `object` itself is the one class whose bare repr is not a mistake: it is
    // what the author asked for
    if class.class_literal(db).known(db) == Some(KnownClass::Object) {
        return None;
    }
    let hierarchy: Vec<_> = class
        .iter_mro(db)
        .filter_map(ClassBase::into_class)
        .take_while(|base| base.class_literal(db).known(db) != Some(KnownClass::Object))
        .map(|base| base.class_literal(db))
        .collect();

    // an exempt base exempts everything that derives from it
    if hierarchy
        .iter()
        .any(|literal| is_named(db, *literal, &settings.implicit_object_repr_exempt_types))
    {
        return None;
    }
    // a listed class is a claim about how its instances actually print, which
    // already accounts for whatever it inherits — so one match settles the
    // whole chain, stub bases and all. `GeneratorType` derives from the
    // `Generator` abc, and neither of them is going to supply a rendering
    let listed = hierarchy
        .iter()
        .any(|literal| is_named(db, *literal, &settings.implicit_object_repr_report_types));
    for literal in &hierarchy {
        // a stub leaves these dunders out whether or not the runtime class has
        // them, so a stub anywhere below the value makes the question
        // undecidable and nothing is claimed
        if !listed && literal.file(db).is_stub(db) {
            return None;
        }
        // `@dataclass` writes a `__repr__` that never appears in the class body
        if literal
            .as_static()
            .is_some_and(|literal| literal.synthesizes_dataclass_repr(db))
        {
            return None;
        }
    }

    // asked of an instance of the class, so a value that *is* a class or a
    // function is asked about `type` and `types.FunctionType` rather than about
    // its own members
    let instance = Type::instance(db, env, class);
    rendering
        .dunders()
        .iter()
        .all(|dunder| {
            instance
                .member_lookup_with_policy(
                    db,
                    env,
                    dunder,
                    MemberLookupPolicy::MRO_NO_OBJECT_FALLBACK
                        | MemberLookupPolicy::NO_INSTANCE_FALLBACK,
                )
                .place
                .is_undefined()
        })
        .then_some(class)
}
