//! lowers the body of a `type def`, which the checker runs in python while it checks

use ruff_python_ast::helpers::{ParameterField, is_top_parameters, is_top_star_marker};
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{self as ast, Expr, PySourceType, PythonVersion, Stmt};
use ruff_python_parser::{ParseOptions, parse_unchecked};
use ruff_text_size::{Ranged, TextLen, TextRange};

use crate::config::{Config, SoundnessPositions};

/// lets the checker run type functions whose bodies are written in basedpython. the checker is a
/// crate below the transpiler, so whatever drives the two together calls this first
pub fn install_type_function_lowering() {
    ty_python_semantic::set_type_function_lowering(lower);
}

fn lower(source: &str, python_version: PythonVersion) -> Result<String, String> {
    // the body runs once, in a process of its own, and its result is read by the checker: what
    // the transpiler adds for a program and for those that import it has no use
    let config = Config {
        min_version: python_version,
        lazy_imports: false,
        soundness: SoundnessPositions::none(),
        class_variance: false,
        generate_dunder_all: false,
        is_type_def_body: true,
        ..Config::default()
    };
    let source = &with_forms_evaluated(source)?;
    // the checker is in the middle of a query on this thread, and a thread reads one database at
    // a time
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(ruff_db::STACK_SIZE)
            .spawn_scoped(scope, || crate::transpile(source, &config))
            .map_err(|error| error.to_string())?
            .join()
            .unwrap_or_else(|_| Err("the transpiler panicked".to_string()))
    })
}

/// `source` with each `(id: int, name: str)`, `(int, *: str)` and `(int) -> str` that is evaluated
/// written as a call, `__by_fields__`, `__by_tuple__` or `__by_callable__`, which `worker.py`
/// defines. `Callable[dynamic, str]` becomes a call of `__by_subscript__`.
///
/// a program gets a class or a `Callable` for one, chosen for what reads its annotations. neither
/// tells the checker all that was written, and the class is one the checker has never seen
fn with_forms_evaluated(source: &str) -> Result<String, String> {
    let options = ParseOptions::from(PySourceType::BasedPython);
    let Some(parsed) = parse_unchecked(source, options).try_into_module() else {
        return Ok(source.to_string());
    };
    if parsed.has_syntax_errors() {
        // the transpiler reports it
        return Ok(source.to_string());
    }
    let mut forms = Forms {
        source,
        edits: Vec::new(),
        error: None,
    };
    forms.visit_body(parsed.suite());
    forms.finish(TextRange::up_to(source.text_len()))
}

struct Forms<'src> {
    source: &'src str,
    edits: Vec<(TextRange, String)>,
    error: Option<String>,
}

impl<'a> Visitor<'a> for Forms<'_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        // a type alias is not evaluated where it is written
        if !stmt.is_type_alias_stmt() {
            walk_stmt(self, stmt);
        }
    }

    // nothing in the body reads these as values
    fn visit_annotation(&mut self, _: &'a Expr) {}
    fn visit_type_params(&mut self, _: &'a ast::TypeParams) {}

    fn visit_expr(&mut self, expr: &'a Expr) {
        let call = match expr {
            Expr::Tuple(tuple) if tuple.is_anon_named_tuple => self.fields(tuple),
            Expr::Tuple(tuple) if tuple.has_parameter_shape() => self.tuple(tuple),
            Expr::CallableType(callable) => self.callable(callable),
            Expr::Subscript(subscript)
                if subscript.ctx.is_load()
                    && let Expr::Tuple(arguments) = &*subscript.slice
                    && let [parameters, returns] = arguments.elts.as_slice()
                    && is_one_argument(parameters)
                    && is_one_argument(returns) =>
            {
                self.subscript(&subscript.value, parameters, returns)
            }
            Expr::Starred(starred) if starred.ctx.is_load() && !starred.is_annotated => self
                .text(&starred.value)
                .map(|value| format!("*__by_unpacked__({value})")),
            _ => {
                walk_expr(self, expr);
                return;
            }
        };
        match call {
            Ok(call) => self.edits.push((expr.range(), call)),
            Err(error) => self.error = Some(error),
        }
    }
}

/// whether `argument` of a subscript is a value of its own: not a `*Xs`, a `name=X` or a slice
fn is_one_argument(argument: &Expr) -> bool {
    !argument.is_slice_expr()
        && matches!(ParameterField::of(argument), ParameterField::Positional(_))
}

impl Forms<'_> {
    /// the text of `range` with the edits made to it
    fn finish(self, range: TextRange) -> Result<String, String> {
        if let Some(error) = self.error {
            return Err(error);
        }
        let mut text = String::new();
        let mut written = range.start();
        for (edited, replacement) in self.edits {
            text.push_str(&self.source[TextRange::new(written, edited.start())]);
            text.push_str(&replacement);
            written = edited.end();
        }
        text.push_str(&self.source[TextRange::new(written, range.end())]);
        Ok(text)
    }

    fn text(&self, expr: &Expr) -> Result<String, String> {
        let mut inner = Forms {
            source: self.source,
            edits: Vec::new(),
            error: None,
        };
        inner.visit_expr(expr);
        // the parentheses keep a line break the brackets around `expr` allowed
        Ok(format!("({})", inner.finish(expr.range())?))
    }

    fn fields(&self, tuple: &ast::ExprTuple) -> Result<String, String> {
        let fields = tuple
            .elts
            .iter()
            .map(|field| match field {
                Expr::Named(named) => {
                    let name = &self.source[named.target.range()];
                    Ok(format!("({name:?}, {})", self.text(&named.value)?))
                }
                Expr::Starred(_) => {
                    Err("a named tuple type cannot unpack another tuple".to_string())
                }
                field => Ok(format!("(None, {})", self.text(field)?)),
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(format!("__by_fields__({})", fields.join(", ")))
    }

    /// `value[parameters, returns]`, which only its value tells to be a `Callable`
    fn subscript(&self, value: &Expr, parameters: &Expr, returns: &Expr) -> Result<String, String> {
        Ok(format!(
            "__by_subscript__({}, {}, {})",
            self.text(value)?,
            self.text(parameters)?,
            self.text(returns)?
        ))
    }

    /// a tuple type with a run in it, `(int, *: str)`
    fn tuple(&self, tuple: &ast::ExprTuple) -> Result<String, String> {
        let elements = tuple
            .elts
            .iter()
            .map(|element| match ParameterField::of(element) {
                ParameterField::Positional(ty) => Ok(format!("(\"one\", {})", self.text(ty)?)),
                ParameterField::Variadic {
                    name: None,
                    annotation,
                } if !annotation.is_starred_expr() => {
                    Ok(format!("(\"any\", {})", self.text(annotation)?))
                }
                ParameterField::Unpack(run) => Ok(format!("(\"unpacked\", {})", self.text(run)?)),
                _ => Err(format!(
                    "`{}` is not a tuple type a type def can make",
                    &self.source[tuple.range()]
                )),
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(format!("__by_tuple__({})", elements.join(", ")))
    }

    /// each parameter as `_by_callable` in `worker.py` takes it, by the rules of
    /// `infer_parameter_spec_elements`
    fn callable(&self, callable: &ast::ExprCallableType) -> Result<String, String> {
        let shape = callable.callable_shape.as_deref();
        if callable.receiver.is_some()
            || shape.is_some_and(|shape| {
                shape.type_params.is_some() || shape.raises.is_some() || !shape.modifiers.is_empty()
            })
        {
            return Err(format!(
                "`{}` has a receiver, a type parameter, a parameter modifier or a `raises` \
                 clause, which a callable made in a type def cannot have",
                &self.source[callable.range()]
            ));
        }
        let returns = self.text(&callable.returns)?;
        if matches!(callable.args.as_slice(), [Expr::EllipsisLiteral(_)])
            || is_top_parameters(&callable.args)
        {
            return Ok(format!("__by_callable__(None, {returns})"));
        }
        let is_past = |marker: Option<u32>, index: usize| {
            marker.is_some_and(|marker| index >= marker as usize)
        };
        let slash = shape.and_then(|shape| shape.slash);
        let star = shape.and_then(|shape| shape.star);
        let parameters = callable
            .args
            .iter()
            .enumerate()
            .map(|(index, parameter)| {
                let (kind, name, ty) = match ParameterField::of(parameter) {
                    ParameterField::Positional(ty) => ("positional", None, ty),
                    ParameterField::Named { name, annotation } => {
                        let kind = if is_past(star, index) {
                            "keyword"
                        } else if slash.is_some() && !is_past(slash, index) {
                            "positional"
                        } else {
                            "either"
                        };
                        (kind, Some(name), annotation)
                    }
                    ParameterField::Variadic { name, annotation } => match annotation {
                        Expr::Starred(run) if !is_top_star_marker(annotation) => {
                            ("unpacked", name, run.value.as_ref())
                        }
                        _ => ("variadic", name, annotation),
                    },
                    ParameterField::Unpack(run) => ("unpacked", None, run),
                    ParameterField::KeywordVariadic { name, annotation } => {
                        match ParameterField::of(annotation) {
                            ParameterField::KeywordUnpack(run) => ("unpacked_keywords", name, run),
                            _ => ("keywords", name, annotation),
                        }
                    }
                    ParameterField::KeywordUnpack(run) => ("unpacked_keywords", None, run),
                };
                if is_top_star_marker(ty) {
                    return Err(format!(
                        "`{}` leaves a parameter unknown, which a callable made in a type def \
                         cannot, unless it is `(...)`",
                        &self.source[callable.range()]
                    ));
                }
                let name = name.map_or_else(
                    || "None".to_string(),
                    |name| format!("{:?}", &self.source[name.range()]),
                );
                Ok(format!("({kind:?}, {name}, {})", self.text(ty)?))
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(format!(
            "__by_callable__([{}], {returns})",
            parameters.join(", ")
        ))
    }
}
