//! the elements a playwright locator in the source finds, as the selector playwright itself
//! builds for it: what an editor highlights in the page a test runs in
//!
//! `page.get_by_role("button", name="Save").first` is
//! `internal:role=button[name="Save"i] >> nth=0`. a locator is only a selector and the page it is
//! of, so it is known without running anything wherever each argument that built it is. this
//! builds it as playwright's python library does, in `_impl/locator.py` and
//! `_impl/isomorphic/locator_utils.py`

use std::fmt::Write as _;
use std::sync::LazyLock;

use regex::Regex;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::find_node::covering_node;
use ruff_python_ast::{self as ast, AnyNodeRef, Expr};
use ruff_text_size::{Ranged, TextRange, TextSize};
use ty_python_core::ProgramFile;
use ty_python_core::definition::DefinitionKind;
use ty_python_semantic::{
    PlaywrightObject, SemanticModel, compiled_pattern, constant_value, is_playwrights_member,
    playwright_object,
};

use crate::Db;

/// how many names and locators inside locators are followed, which bounds one that is written in
/// terms of itself
const MAX_DEPTH: usize = 16;

/// a locator in the source and the selector it stands for
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaywrightLocator {
    /// the expression that is the locator
    pub range: TextRange,
    pub selector: String,
}

/// the locator at `offset`: the smallest expression there that is one, so on `first` in
/// `page.locator("a").first.click()` all but the `.click()`, and on `click` too
///
/// `None` where there is none, or where its selector depends on something only a run knows.
/// `test_id_attribute` is the attribute `get_by_test_id` reads, which a project can set
pub fn playwright_locator(
    db: &dyn Db,
    file: ProgramFile<'_>,
    offset: TextSize,
    test_id_attribute: &str,
) -> Option<PlaywrightLocator> {
    let parsed = parsed_module(db, file.python_file(db)).load(db);
    let model = SemanticModel::new(db, file);
    let builder = SelectorBuilder {
        model: &model,
        test_id_attribute,
    };

    let covering = covering_node(parsed.syntax().into(), TextRange::empty(offset));
    let locator = covering.ancestors().find_map(|node| {
        let expression = node.as_expr_ref()?;
        let is_locator =
            |expression| playwright_object(&model, expression) == Some(PlaywrightObject::Locator);
        if is_locator(expression) {
            return Some(expression);
        }
        // on the name of a method, the locator is what the method is called on
        let AnyNodeRef::ExprAttribute(attribute) = node else {
            return None;
        };
        let receiver = ast::ExprRef::from(&attribute.value);
        (attribute.attr.range().contains_inclusive(offset) && is_locator(receiver))
            .then_some(receiver)
    })?;
    let selector = builder.locator(locator, MAX_DEPTH)?;
    Some(PlaywrightLocator {
        range: locator.range(),
        selector,
    })
}

/// text to look for
enum Text {
    Exactly(String),
    /// a javascript regular expression, as playwright writes one in a selector
    Pattern(String),
}

/// what playwright puts a `\` before in a regular expression: a quote, which would end the part of
/// the selector the expression is in, with an even number of `\` ahead of it. playwright misses the
/// second of two quotes in a row and drops all but two of the `\`, and this is its own expression,
/// so that the selector is the one it builds
static QUOTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(^|[^\\])(\\\\)*(["'`])"#).expect("the pattern to be a valid regular expression")
});

/// whether playwright takes `source` as a javascript regular expression. it refuses what only
/// python reads: `\A` and `\Z`, `(?P<name>...)`, `(?#...)`, `(?i)` and `{,3}`, unless escaped or in
/// a `[...]`
fn is_javascript_pattern(source: &str) -> bool {
    let mut rest = source;
    let mut in_class = false;
    while let Some(character) = rest.chars().next() {
        if character == '\\' {
            if !in_class
                && [r"\A", r"\Z", r"\z"]
                    .iter()
                    .any(|only| rest.starts_with(only))
            {
                return false;
            }
            let mut characters = rest.chars();
            characters.nth(1);
            rest = characters.as_str();
            continue;
        }
        if in_class {
            in_class = character != ']';
        } else if character == '[' {
            in_class = true;
            // a `]` that comes first is one of the characters
            rest = &rest[1..];
            rest = rest.strip_prefix('^').unwrap_or(rest);
            rest = rest.strip_prefix(']').unwrap_or(rest);
            continue;
        } else if ONLY_PYTHON.is_match(rest) {
            return false;
        }
        rest = &rest[character.len_utf8()..];
    }
    true
}

static ONLY_PYTHON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\{,[0-9]*\}|\(\?P[<=]|\(\?#|\(\?[aiLmsux]+\))")
        .expect("the pattern to be a valid regular expression")
});

struct SelectorBuilder<'a, 'db> {
    model: &'a SemanticModel<'db>,
    test_id_attribute: &'a str,
}

/// what a locator is built on
enum Base {
    Page,
    Locator(String),
    Frame(String),
}

/// what `page.frame_locator()` is given to look in every frame
const ANY_FRAME: &str = "internal:control=any-frame";

impl Base {
    /// the selector of what `selector` finds inside this
    fn child(&self, selector: &str) -> String {
        match self {
            Self::Page => selector.to_owned(),
            Self::Locator(base) => format!("{base} >> {selector}"),
            Self::Frame(frame) if frame == ANY_FRAME => format!("{frame} >> {selector}"),
            Self::Frame(frame) => {
                format!("{frame} >> internal:control=enter-frame >> {selector}")
            }
        }
    }
}

impl SelectorBuilder<'_, '_> {
    fn locator(&self, expression: ast::ExprRef<'_>, depth: usize) -> Option<String> {
        match self.object(expression, depth)? {
            Base::Locator(selector) => Some(selector),
            Base::Page | Base::Frame(_) => None,
        }
    }

    fn object(&self, expression: ast::ExprRef<'_>, depth: usize) -> Option<Base> {
        let depth = depth.checked_sub(1)?;
        if playwright_object(self.model, expression)? == PlaywrightObject::Page {
            return Some(Base::Page);
        }
        match expression {
            ast::ExprRef::Name(name) => self.name(name, depth),
            ast::ExprRef::Named(named) => self.object((&*named.value).into(), depth),
            ast::ExprRef::Attribute(attribute) => self.property(attribute, depth),
            ast::ExprRef::Call(call) => self.call(call, depth),
            _ => None,
        }
    }

    /// a name is what the one assignment that can reach it gives it
    fn name(&self, name: &ast::ExprName, depth: usize) -> Option<Base> {
        let db = self.model.db();
        let reaching = self.model.reaching_definitions(name)?;
        let [definition] = reaching.definitions() else {
            return None;
        };
        if !reaching.identifies_all_bindings()
            || definition.program_file(db) != self.model.program_file()
        {
            return None;
        }
        let module = parsed_module(db, definition.python_file(db)).load(db);
        let (target, value) = match definition.kind(db) {
            DefinitionKind::Assignment(assignment) => {
                (assignment.target(&module), assignment.value(&module))
            }
            DefinitionKind::AnnotatedAssignment(assignment) => {
                (assignment.target(&module), assignment.value(&module)?)
            }
            _ => return None,
        };
        // the target of an unpacking is only a part of the value
        if !target.is_name_expr() || playwright_object(self.model, value.into()).is_none() {
            return None;
        }
        self.object(value.into(), depth)
    }

    /// what `attribute` is read of, where it is playwright's own
    fn base(&self, attribute: &ast::ExprAttribute, depth: usize) -> Option<Base> {
        let base = (&*attribute.value).into();
        is_playwrights_member(self.model, base, &attribute.attr)
            .then(|| self.object(base, depth))
            .flatten()
    }

    fn property(&self, attribute: &ast::ExprAttribute, depth: usize) -> Option<Base> {
        let base = self.base(attribute, depth)?;
        match (base, attribute.attr.as_str()) {
            (Base::Locator(base), "first") => Some(Base::Locator(format!("{base} >> nth=0"))),
            (Base::Locator(base), "last") => Some(Base::Locator(format!("{base} >> nth=-1"))),
            (Base::Locator(base), "visible") => {
                Some(Base::Locator(format!("{base} >> visible=true")))
            }
            (Base::Locator(base), "content_frame") => Some(Base::Frame(base)),
            (Base::Frame(frame), "owner") => Some(Base::Locator(frame)),
            (Base::Frame(frame), "first") if frame != ANY_FRAME => {
                Some(Base::Frame(format!("{frame} >> nth=0")))
            }
            (Base::Frame(frame), "last") if frame != ANY_FRAME => {
                Some(Base::Frame(format!("{frame} >> nth=-1")))
            }
            _ => None,
        }
    }

    fn call(&self, call: &ast::ExprCall, depth: usize) -> Option<Base> {
        let attribute = call.func.as_attribute_expr()?;
        // an unpacked argument can be any of the parameters
        if call
            .arguments
            .iter_source_order()
            .any(ast::ArgOrKeyword::is_variadic)
        {
            return None;
        }
        let base = self.base(attribute, depth)?;
        let arguments = Arguments {
            builder: self,
            written: &call.arguments,
            depth,
        };
        let method = attribute.attr.as_str();
        let found = |selector: String| Some(Base::Locator(base.child(&selector)));
        match method {
            "locator" => {
                let parameter = match base {
                    Base::Page => "selector",
                    Base::Locator(_) | Base::Frame(_) => "selector_or_locator",
                };
                let argument = arguments.required(parameter)?;
                let selector = if let Some(selector) = self.string(argument) {
                    base.child(&selector)
                } else {
                    let inner = self.locator(argument.into(), depth)?;
                    match &base {
                        Base::Locator(base) => format!("{base} >> internal:chain={}", json(&inner)),
                        Base::Page | Base::Frame(_) => base.child(&inner),
                    }
                };
                Some(Base::Locator(arguments.filtered(selector)?))
            }
            "filter" => {
                let Base::Locator(selector) = base else {
                    return None;
                };
                Some(Base::Locator(arguments.filtered(selector)?))
            }
            "frame_locator" => {
                let selector = match arguments.get("selector", Some(0)) {
                    Some(selector) => self.string(selector)?,
                    None if matches!(base, Base::Page) => {
                        return Some(Base::Frame(ANY_FRAME.to_owned()));
                    }
                    None => return None,
                };
                Some(Base::Frame(base.child(&selector)))
            }
            "nth" => {
                let index = arguments.required("index")?;
                let index = constant_value(self.model, index)?.into_int()?;
                match base {
                    Base::Locator(base) => Some(Base::Locator(format!("{base} >> nth={index}"))),
                    Base::Frame(frame) if frame != ANY_FRAME => {
                        Some(Base::Frame(format!("{frame} >> nth={index}")))
                    }
                    Base::Page | Base::Frame(_) => None,
                }
            }
            "and_" | "or_" | "within" => {
                let Base::Locator(selector) = base else {
                    return None;
                };
                let other = self.locator(arguments.required("locator")?.into(), depth)?;
                Some(Base::Locator(match method {
                    "and_" => format!("{selector} >> internal:and={}", json(&other)),
                    "or_" => format!("{selector} >> internal:or={}", json(&other)),
                    _ => format!("{other} >> internal:chain={}", json(&selector)),
                }))
            }
            "describe" => {
                let description = self.string(arguments.required("description")?)?;
                found(format!("internal:describe={}", json(&description)))
            }
            "get_by_text" => found(format!("internal:text={}", arguments.text_body()?)),
            "get_by_label" => found(format!("internal:label={}", arguments.text_body()?)),
            "get_by_alt_text" => found(arguments.attribute("alt")?),
            "get_by_title" => found(arguments.attribute("title")?),
            "get_by_placeholder" => found(arguments.attribute("placeholder")?),
            "get_by_test_id" => {
                let test_id = self.text(arguments.required("test_id")?)?;
                let attribute = if self.test_id_attribute.contains(',') {
                    json(self.test_id_attribute)
                } else {
                    self.test_id_attribute.to_owned()
                };
                found(format!(
                    "internal:testid=[{attribute}={}]",
                    attribute_text(&test_id, true)
                ))
            }
            "get_by_role" => found(arguments.role()?),
            _ => None,
        }
    }

    fn string(&self, expression: &Expr) -> Option<String> {
        constant_value(self.model, expression)?.into_string()
    }

    fn text(&self, expression: &Expr) -> Option<Text> {
        if let Some(text) = self.string(expression) {
            return Some(Text::Exactly(text));
        }
        let pattern = compiled_pattern(self.model, expression.as_call_expr()?)?;
        if !is_javascript_pattern(&pattern.source) {
            return None;
        }
        let escaped = QUOTE.replace_all(&pattern.source, r"${1}${2}\${3}");
        let mut source = format!("/{}", escaped.replace(">>", r"\>\>"));
        source.push('/');
        for (is_set, flag) in [
            (pattern.ignore_case, 'i'),
            (pattern.dot_all, 's'),
            (pattern.multiline, 'm'),
        ] {
            if is_set {
                source.push(flag);
            }
        }
        Some(Text::Pattern(source))
    }
}

/// the arguments of a call that makes a locator, whose parameters after the first are all
/// passed by name
struct Arguments<'a, 'b, 'db> {
    builder: &'a SelectorBuilder<'b, 'db>,
    written: &'a ast::Arguments,
    depth: usize,
}

impl<'a> Arguments<'a, '_, '_> {
    /// the argument passed, but for `None`, which each of these methods reads as nothing passed
    fn get(&self, name: &str, position: Option<usize>) -> Option<&'a Expr> {
        let argument = match position {
            Some(position) => self.written.find_argument_value(name, position),
            None => self
                .written
                .find_keyword(name)
                .map(|keyword| &keyword.value),
        };
        argument.filter(|argument| !argument.is_none_literal_expr())
    }

    fn required(&self, name: &str) -> Option<&'a Expr> {
        self.get(name, Some(0))
    }

    /// the `bool` passed as `name`, `Some(None)` for none and `None` for one that isn't known
    #[expect(
        clippy::option_option,
        reason = "an argument left out and one that can't be read are different answers"
    )]
    fn flag(&self, name: &str) -> Option<Option<bool>> {
        match self.get(name, None) {
            Some(argument) => constant_value(self.builder.model, argument)?
                .into_bool()
                .map(Some),
            None => Some(None),
        }
    }

    fn exact(&self) -> Option<bool> {
        Some(self.flag("exact")?.unwrap_or(false))
    }

    /// the text that is the first argument, as `internal:text=` and `internal:label=` take it
    fn text_body(&self) -> Option<String> {
        let text = self.builder.text(self.required("text")?)?;
        Some(quoted_text(&text, self.exact()?))
    }

    fn attribute(&self, attribute: &str) -> Option<String> {
        let text = self.builder.text(self.required("text")?)?;
        Some(format!(
            "internal:attr=[{attribute}={}]",
            attribute_text(&text, self.exact()?)
        ))
    }

    fn role(&self) -> Option<String> {
        let mut selector = format!(
            "internal:role={}",
            self.builder.string(self.required("role")?)?
        );
        let flag = |selector: &mut String, property: &str, parameter: &str| {
            if let Some(value) = self.flag(parameter)? {
                let _ = write!(selector, "[{property}={value}]");
            }
            Some(())
        };
        flag(&mut selector, "checked", "checked")?;
        flag(&mut selector, "disabled", "disabled")?;
        flag(&mut selector, "selected", "selected")?;
        flag(&mut selector, "expanded", "expanded")?;
        flag(&mut selector, "include-hidden", "include_hidden")?;
        if let Some(level) = self.get("level", None) {
            let level = constant_value(self.builder.model, level)?.into_int()?;
            let _ = write!(selector, "[level={level}]");
        }
        for property in ["name", "description"] {
            if let Some(text) = self.get(property, None) {
                let text = attribute_text(&self.builder.text(text)?, self.exact()?);
                let _ = write!(selector, "[{property}={text}]");
            }
        }
        flag(&mut selector, "pressed", "pressed")?;
        Some(selector)
    }

    /// `selector`, and the filters `locator` and `filter` take
    fn filtered(&self, mut selector: String) -> Option<String> {
        for (parameter, engine) in [
            ("has_text", "internal:has-text"),
            ("has_not_text", "internal:has-not-text"),
        ] {
            if let Some(text) = self.get(parameter, None) {
                let text = self.builder.text(text)?;
                // playwright reads empty text as none
                if !matches!(&text, Text::Exactly(text) if text.is_empty()) {
                    let _ = write!(selector, " >> {engine}={}", quoted_text(&text, false));
                }
            }
        }
        for (parameter, engine) in [("has", "internal:has"), ("has_not", "internal:has-not")] {
            if let Some(locator) = self.get(parameter, None) {
                let inner = self.builder.locator(locator.into(), self.depth)?;
                let _ = write!(selector, " >> {engine}={}", json(&inner));
            }
        }
        if let Some(visible) = self.flag("visible")? {
            let _ = write!(selector, " >> visible={visible}");
        }
        Some(selector)
    }
}

/// `text` as a json string, as `json.dumps(text, ensure_ascii=False)` writes it
fn json(text: &str) -> String {
    let mut json = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => json.push_str("\\\""),
            '\\' => json.push_str("\\\\"),
            '\n' => json.push_str("\\n"),
            '\r' => json.push_str("\\r"),
            '\t' => json.push_str("\\t"),
            '\u{8}' => json.push_str("\\b"),
            '\u{c}' => json.push_str("\\f"),
            character if character < ' ' => {
                let _ = write!(json, "\\u{:04x}", u32::from(character));
            }
            character => json.push(character),
        }
    }
    json.push('"');
    json
}

const fn case(exact: bool) -> char {
    if exact { 's' } else { 'i' }
}

fn quoted_text(text: &Text, exact: bool) -> String {
    match text {
        Text::Exactly(text) => format!("{}{}", json(text), case(exact)),
        Text::Pattern(pattern) => pattern.clone(),
    }
}

/// `text` as the value of an attribute, in which only a `\` and a `"` are escaped
fn attribute_text(text: &Text, exact: bool) -> String {
    match text {
        Text::Exactly(text) => format!(
            "\"{}\"{}",
            text.replace('\\', "\\\\").replace('"', "\\\""),
            case(exact)
        ),
        Text::Pattern(pattern) => pattern.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::{PlaywrightLocator, playwright_locator};
    use crate::tests::CursorTest;

    const STUB: &str = r#"
import re
from typing import Self

type Text = str | re.Pattern[str]

class _Finds:
    def get_by_text(self, text: Text, *, exact: bool | None = None) -> Locator: ...
    def get_by_label(self, text: Text, *, exact: bool | None = None) -> Locator: ...
    def get_by_alt_text(self, text: Text, *, exact: bool | None = None) -> Locator: ...
    def get_by_title(self, text: Text, *, exact: bool | None = None) -> Locator: ...
    def get_by_placeholder(self, text: Text, *, exact: bool | None = None) -> Locator: ...
    def get_by_test_id(self, test_id: Text) -> Locator: ...
    def get_by_role(
        self, role: str, *, checked: bool | None = None, description: Text | None = None,
        disabled: bool | None = None, exact: bool | None = None, expanded: bool | None = None,
        include_hidden: bool | None = None, level: int | None = None, name: Text | None = None,
        pressed: bool | None = None, selected: bool | None = None,
    ) -> Locator: ...

class Page(_Finds):
    def locator(
        self, selector: str, *, has_text: Text | None = None, has_not_text: Text | None = None,
        has: Locator | None = None, has_not: Locator | None = None,
    ) -> Locator: ...
    def frame_locator(self, selector: str | None = None) -> FrameLocator: ...

class Locator(_Finds):
    def locator(
        self, selector_or_locator: str | Locator, *, has_text: Text | None = None,
        has_not_text: Text | None = None, has: Locator | None = None,
        has_not: Locator | None = None,
    ) -> Self: ...
    def filter(
        self, *, has_text: Text | None = None, has_not_text: Text | None = None,
        has: Locator | None = None, has_not: Locator | None = None, visible: bool | None = None,
    ) -> Locator: ...
    def frame_locator(self, selector: str) -> FrameLocator: ...
    def nth(self, index: int) -> Locator: ...
    def and_(self, locator: Locator) -> Locator: ...
    def or_(self, locator: Locator) -> Locator: ...
    def within(self, locator: Locator) -> Locator: ...
    def describe(self, description: str) -> Locator: ...
    def click(self) -> None: ...
    @property
    def first(self) -> Locator: ...
    @property
    def last(self) -> Locator: ...
    @property
    def visible(self) -> Locator: ...
    @property
    def content_frame(self) -> FrameLocator: ...

class FrameLocator(_Finds):
    def locator(
        self, selector_or_locator: str | Locator, *, has_text: Text | None = None,
    ) -> Locator: ...
    def frame_locator(self, selector: str) -> FrameLocator: ...
    def nth(self, index: int) -> FrameLocator: ...
    @property
    def first(self) -> FrameLocator: ...
    @property
    def last(self) -> FrameLocator: ...
    @property
    def owner(self) -> Locator: ...
"#;

    /// the text of the locator at the `<CURSOR>` in `source` and its selector
    fn locator_with(source: &str, test_id_attribute: &str) -> Option<(String, String)> {
        let test = CursorTest::builder()
            .source("playwright/__init__.pyi", "")
            .source("playwright/sync_api.pyi", STUB)
            .source("main.by", source)
            .build();
        let PlaywrightLocator { range, selector } = playwright_locator(
            &test.db,
            test.program_file(test.cursor.file),
            test.cursor.offset,
            test_id_attribute,
        )?;
        Some((test.cursor.source[range].to_string(), selector))
    }

    /// what is found for `body`, the body of a function that is passed a `Page`
    fn locator(body: &str) -> Option<(String, String)> {
        let body = body.replace('\n', "\n    ");
        locator_with(
            &format!(
                "import re\nfrom playwright.sync_api import Locator, Page\n\n\
                 def f(page: Page, given: Locator, text: str, flag: bool):\n    {body}\n"
            ),
            "data-testid",
        )
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with the answer of `locator`"
    )]
    fn found(text: &str, selector: &str) -> Option<(String, String)> {
        Some((text.to_owned(), selector.to_owned()))
    }

    /// each locator, and the selector playwright 1.66 holds for it
    const PLAYWRIGHT_S: &[(&str, &str)] = &[
        (r##"page.locator("div > a")"##, r##"div > a"##),
        (r##"page.locator("a").locator("b")"##, r##"a >> b"##),
        (
            r##"page.locator("a").locator(page.locator("b"))"##,
            r##"a >> internal:chain="b""##,
        ),
        (
            r##"page.locator("li", has_text="x\"y")"##,
            r##"li >> internal:has-text="x\"y"i"##,
        ),
        (
            r##"page.locator("li", has=page.get_by_text("x"), has_not=page.get_by_text("z", exact=True))"##,
            r##"li >> internal:has="internal:text=\"x\"i" >> internal:has-not="internal:text=\"z\"s""##,
        ),
        (
            r##"page.locator("li").filter(has_not_text="no", visible=True)"##,
            r##"li >> internal:has-not-text="no"i >> visible=true"##,
        ),
        (r##"page.locator("li").filter(has_text="")"##, r##"li"##),
        (
            r##"page.get_by_role("button", name="Save")"##,
            r##"internal:role=button[name="Save"i]"##,
        ),
        (
            r##"page.get_by_role("button", name="Save", exact=True, pressed=False, checked=True, include_hidden=True)"##,
            r##"internal:role=button[checked=true][include-hidden=true][name="Save"s][pressed=false]"##,
        ),
        (
            r##"page.get_by_role("heading", level=2, description="d", expanded=True, selected=False, disabled=True)"##,
            r##"internal:role=heading[disabled=true][selected=false][expanded=true][level=2][description="d"i]"##,
        ),
        (
            r##"page.get_by_role("button", name=re.compile("save|\"ok\"", re.I | re.M))"##,
            r##"internal:role=button[name=/save|\"ok\"/im]"##,
        ),
        (
            r##"page.get_by_text("it's \\ é\n")"##,
            r##"internal:text="it's \\ é\n"i"##,
        ),
        (
            r##"page.get_by_text(re.compile("a >> b/c"))"##,
            r##"internal:text=/a \>\> b/c/"##,
        ),
        (
            r##"page.get_by_text(re.compile('""'))"##,
            r##"internal:text=/\""/"##,
        ),
        (
            r##"page.get_by_text(re.compile(r'\\\\"'))"##,
            r##"internal:text=/\\\"/"##,
        ),
        (
            r##"page.get_by_text(re.compile(r"[](?i)\A]\(?i"))"##,
            r##"internal:text=/[](?i)\A]\(?i/"##,
        ),
        (
            r##"page.get_by_label("Name", exact=True)"##,
            r##"internal:label="Name"s"##,
        ),
        (
            r##"page.get_by_alt_text("a\"b\\c")"##,
            r##"internal:attr=[alt="a\"b\\c"i]"##,
        ),
        (
            r##"page.get_by_title("t")"##,
            r##"internal:attr=[title="t"i]"##,
        ),
        (
            r##"page.get_by_placeholder("p", exact=True)"##,
            r##"internal:attr=[placeholder="p"s]"##,
        ),
        (
            r##"page.get_by_test_id("save")"##,
            r##"internal:testid=[data-testid="save"s]"##,
        ),
        (
            r##"page.get_by_test_id(re.compile("^s", re.DOTALL))"##,
            r##"internal:testid=[data-testid=/^s/s]"##,
        ),
        (r##"page.locator("li").first"##, r##"li >> nth=0"##),
        (r##"page.locator("li").last"##, r##"li >> nth=-1"##),
        (r##"page.locator("li").nth(2)"##, r##"li >> nth=2"##),
        (r##"page.locator("li").nth(-2)"##, r##"li >> nth=-2"##),
        (
            r##"page.locator("a").and_(page.locator("b"))"##,
            r##"a >> internal:and="b""##,
        ),
        (
            r##"page.locator("a").or_(page.get_by_text("b").first)"##,
            r##"a >> internal:or="internal:text=\"b\"i >> nth=0""##,
        ),
        (
            r##"page.locator("a").describe("the a")"##,
            r##"a >> internal:describe="the a""##,
        ),
        (
            r##"page.frame_locator("iframe").get_by_text("x")"##,
            r##"iframe >> internal:control=enter-frame >> internal:text="x"i"##,
        ),
        (
            r##"page.frame_locator("iframe").first.locator("a")"##,
            r##"iframe >> nth=0 >> internal:control=enter-frame >> a"##,
        ),
        (
            r##"page.frame_locator("iframe").nth(1).frame_locator("#in").locator(page.locator("a"))"##,
            r##"iframe >> nth=1 >> internal:control=enter-frame >> #in >> internal:control=enter-frame >> a"##,
        ),
        (r##"page.frame_locator("iframe").owner"##, r##"iframe"##),
        (
            r##"page.locator("iframe").content_frame.get_by_role("link")"##,
            r##"iframe >> internal:control=enter-frame >> internal:role=link"##,
        ),
        (
            r##"page.locator("div").frame_locator("iframe").last.locator("a", has_text="b")"##,
            r##"div >> iframe >> nth=-1 >> internal:control=enter-frame >> a >> internal:has-text="b"i"##,
        ),
        (
            r##"page.locator("a").locator("b", has_text=None)"##,
            r##"a >> b"##,
        ),
        (r##"page.locator("a").visible"##, r##"a >> visible=true"##),
        (
            r##"page.locator("a").within(page.locator("b"))"##,
            r##"b >> internal:chain="a""##,
        ),
        (
            r##"page.frame_locator().locator("a")"##,
            r##"internal:control=any-frame >> a"##,
        ),
    ];

    #[test]
    fn a_selector_is_the_one_playwright_builds() {
        let mut wrong = Vec::new();
        for (source, selector) in PLAYWRIGHT_S {
            let answer = locator(&format!("{source}<CURSOR>"));
            if answer != found(source, selector) {
                wrong.push(format!("{source}\n  {selector}\n  {answer:?}"));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn the_locator_is_the_smallest_one_at_the_position() {
        let button = r#"page.get_by_role("button")"#;
        let selector = "internal:role=button";
        // the name of a method that finds nothing is on what it is called on
        assert_eq!(
            locator(r#"page.get_by_role("button").first.cl<CURSOR>ick()"#),
            found(
                r#"page.get_by_role("button").first"#,
                "internal:role=button >> nth=0"
            )
        );
        assert_eq!(
            locator(r#"page.get_by_role("but<CURSOR>ton").first.click()"#),
            found(button, selector)
        );
        assert_eq!(
            locator(r#"page.get_by_<CURSOR>role("button").first.click()"#),
            found(button, selector)
        );
        assert_eq!(
            locator(r#"page.locator("li", has=page.locator("<CURSOR>a"))"#),
            found(r#"page.locator("a")"#, "a")
        );
        assert_eq!(locator("pa<CURSOR>ge.title()"), None);
    }

    #[test]
    fn a_name_is_what_its_one_assignment_gives_it() {
        assert_eq!(
            locator("save = page.locator(\"a\")\nsa<CURSOR>ve.click()"),
            found("save", "a")
        );
        assert_eq!(
            locator(
                "let role = \"button\"\nsave = page.get_by_role(role)\nsave.first.cl<CURSOR>ick()"
            ),
            found("save.first", "internal:role=button >> nth=0")
        );
        // which of the two is clicked depends on the run
        assert_eq!(
            locator(
                "save = page.locator(\"a\")\nif flag:\n    save = page.locator(\"b\")\nsa<CURSOR>ve.click()"
            ),
            None
        );
        assert_eq!(
            locator(
                "save = page.locator(\"a\")\nwhile flag:\n    save = save.locator(\"b\")\nsa<CURSOR>ve.click()"
            ),
            None
        );
        assert_eq!(
            locator("a, b = page.locator(\"a\"), page.locator(\"b\")\n<CURSOR>b.click()"),
            None
        );
    }

    #[test]
    fn what_only_a_run_knows_is_not_answered() {
        assert_eq!(locator("page.locator(text)<CURSOR>"), None);
        assert_eq!(locator("given.first<CURSOR>"), None);
        assert_eq!(
            locator(r#"page.get_by_role("button", name="a", exact=flag)<CURSOR>"#),
            None
        );
        assert_eq!(
            locator(r#"page.get_by_text(re.compile("a", re.VERBOSE))<CURSOR>"#),
            None
        );
        assert_eq!(locator("page.get_by_text(**{})<CURSOR>"), None);
        // playwright refuses these, which javascript reads differently or not at all
        for pattern in [r"\A", r"a\Z", "(?P<x>a)", "(?i)a", "a{,3}", "(?#c)a"] {
            assert_eq!(
                locator(&format!(
                    r#"page.get_by_text(re.compile(r"{pattern}"))<CURSOR>"#
                )),
                None,
                "{pattern}"
            );
        }
        assert_eq!(locator("page.frame_locator().first.owner<CURSOR>"), None);
    }

    #[test]
    fn a_method_a_subclass_overrides_is_not_playwright_s() {
        let on = |method: &str| {
            locator_with(
                &format!(
                    "from playwright.sync_api import Locator, Page\n\n\
                     class Mine(Page):\n    \
                     def get_by_text(self, text: str) -> Locator:\n        \
                     return super().get_by_text(f\"[{{text}}]\")\n\n\
                     def f(page: Mine):\n    page.{method}(\"a\")<CURSOR>\n"
                ),
                "data-testid",
            )
        };
        assert_eq!(on("get_by_text"), None);
        assert_eq!(on("locator"), found(r#"page.locator("a")"#, "a"));
    }

    #[test]
    fn a_test_id_is_read_from_the_attribute_given() {
        let source = "from playwright.sync_api import Page\n\n\
                      def f(page: Page):\n    page.get_by_test_id(\"a\")<CURSOR>\n";
        assert_eq!(
            locator_with(source, "data-pw"),
            found(
                r#"page.get_by_test_id("a")"#,
                r#"internal:testid=[data-pw="a"s]"#
            )
        );
        assert_eq!(
            locator_with(source, "data-pw,x"),
            found(
                r#"page.get_by_test_id("a")"#,
                r#"internal:testid=["data-pw,x"="a"s]"#
            )
        );
    }
}
