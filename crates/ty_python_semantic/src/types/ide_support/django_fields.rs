//! basedpython: what the editor answers inside a string that names django model fields, and in
//! the name of a keyword that does, `place__icontains` in `filter(place__icontains="a")`
//!
//! a string is found to name fields the way the checker finds it: the code that reads it is
//! asked for the strings it reads (see [`django::class_attribute_field_strings`] and
//! [`django::queryset_call_field_strings`]), and the one under the cursor is read against its
//! model with the very reading the checker reports from. a keyword is found among the keywords
//! the checker reads (see [`django::queryset_call_field_keywords`] and, for the `Q`s of a model's
//! constraints, [`django::class_attribute_field_strings`]), and read as a string of the same text

use ruff_db::parsed::parsed_module;
use ruff_python_ast::find_node::covering_node;
use ruff_python_ast::name::Name;
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::transformer::{Transformer, walk_arguments};
use ruff_python_ast::{self as ast, AnyNodeRef};
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_python_core::semantic_index;

use super::definitions_for_attribute_in_class_hierarchy;
use crate::types::dedicated::django::{self, FieldString};
use crate::types::infer::original_class_type;
use crate::types::{BoundMethodType, ClassLiteral, StaticClassLiteral, Type};
use crate::{HasType, ResolvedDefinition, SemanticModel};

/// a string naming django model fields, at a position in it
pub struct DjangoFieldStringAt<'db> {
    /// the segment of the string the position is in: a `__`-separated part of a path, the
    /// prefix a reading strips left out
    pub range: TextRange,
    /// what the code reading the string does with the field
    pub uses: &'static str,
    /// the field the segment names on each model the string is read against, where it names one
    pub targets: Vec<DjangoFieldTarget<'db>>,
    /// the fields the segment may be completed to, of the model the path before it reaches.
    /// only [`django_field_string_completions_at`] gives them
    pub candidates: Vec<DjangoFieldCandidate<'db>>,
    /// whether the string is a name written where an argument goes, `na` in `filter(na)`, which
    /// is the name of a keyword once it is followed by `=`. only
    /// [`django_field_string_completions_at`] gives one
    pub is_argument: bool,
    /// whether the segment is the first of its path
    pub is_first: bool,
}

/// a field, or another attribute, a segment of a field string names
pub struct DjangoFieldTarget<'db> {
    /// the model, form or serializer the name is declared on
    pub owner: Name,
    /// the name it is declared under
    pub name: Name,
    pub definitions: Vec<ResolvedDefinition<'db>>,
    /// the field's type, as declared
    pub ty: Option<Type<'db>>,
    /// whether django gives the field `null=True`, where it is a model field
    pub null: Option<bool>,
    /// whether the segment spans the relation the field declares from the model it points at
    pub reverse: bool,
    /// the text django spells the member the segment names with before and after the field's
    /// name, where the segment names a member django spells from it: `("", "_id")` for the
    /// attname `author_id`, `("get_", "_display")` for `get_color_display`
    pub spelling: Option<(Box<str>, Box<str>)>,
}

/// a field a segment of a field string may be completed to
pub struct DjangoFieldCandidate<'db> {
    pub name: Name,
    /// the type of what the name names on the model, where it names a field or an attribute
    pub ty: Option<Type<'db>>,
}

/// the string naming django model fields at `offset`, where there is one
pub fn django_field_string_at<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
) -> Option<DjangoFieldStringAt<'db>> {
    field_string_reading(model, offset, false)
}

/// [`django_field_string_at`], with the fields the segment at `offset` may be completed to. a
/// name written where an argument of a call goes, or nothing yet, is read too as the name of a
/// keyword being written: `na` in `filter(na)`
pub fn django_field_string_completions_at<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
) -> Option<DjangoFieldStringAt<'db>> {
    field_string_reading(model, offset, true)
}

fn field_string_reading<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
    with_candidates: bool,
) -> Option<DjangoFieldStringAt<'db>> {
    let db = model.db();
    let env = model.program_environment();
    let FoundString {
        string,
        siblings,
        method,
        is_keyword,
        is_argument,
    } = field_string_at(model, offset, with_candidates)?;
    // the names the other entries of its list give are left out of a first segment, and the
    // names of the other keywords of a call out of a keyword's, which python refuses twice
    let siblings: FxHashSet<&str> = siblings.iter().map(|sibling| &**sibling).collect();
    let no_siblings = FxHashSet::default();
    // a position on the string's prefix or opening quotes is before its value
    let within = offset.checked_sub(string.text_start?)?.to_usize();
    if within > string.value.len() {
        return None;
    }

    let mut range = None;
    let mut is_first = true;
    let mut targets = Vec::new();
    let mut candidates: Vec<DjangoFieldCandidate<'db>> = Vec::new();
    for &read_on in &string.models {
        let path = string.read(db, &env, read_on);
        let (span, segment_model, first, names) = match path.segment_at(within) {
            Some((span, segment)) => (
                span.clone(),
                segment.model,
                segment.index == 0,
                Some(&segment.names),
            ),
            // a string with nothing to read yet, `""` or `"-"`, is a first segment to write
            None if path.segments.is_empty() => (within..within, read_on, true, None),
            None => continue,
        };
        if range.is_none() {
            range = string.source_range(&span);
            is_first = first;
        }
        if let Some(names) = names
            && let Some(target) = target(model, names, segment_model)
        {
            targets.push(target);
        }
        if with_candidates && !matches!(names, Some(django::SegmentNames::Lookup)) {
            let taken = if first && !is_keyword {
                &siblings
            } else {
                &no_siblings
            };
            let before = string.value.get(..span.start).unwrap_or_default();
            let found = django::field_candidates(
                db,
                &env,
                &string,
                read_on,
                span.start,
                segment_model,
                taken,
            );
            for (name, ty) in found {
                let named = is_keyword && siblings.contains(format!("{before}{name}").as_str());
                if !named && !candidates.iter().any(|candidate| candidate.name == name) {
                    candidates.push(DjangoFieldCandidate { name, ty });
                }
            }
        }
        // after a field, the names of its lookups and transforms
        if with_candidates {
            let before = string.value.get(..span.start).unwrap_or_default();
            for name in django::lookup_candidates(db, &env, &string, read_on, span.start) {
                let named = is_keyword && siblings.contains(format!("{before}{name}").as_str());
                if !named && !candidates.iter().any(|candidate| candidate.name == name) {
                    candidates.push(DjangoFieldCandidate { name, ty: None });
                }
            }
        }
    }
    // a name the queryset's chain added is resolved before the model's fields
    if with_candidates
        && let Some(method) = method
        && string
            .value
            .get(..within)
            .is_some_and(|before| !before.contains("__"))
    {
        for name in django::added_names_given(db, &env, method, &string) {
            if !siblings.contains(name.as_str())
                && !candidates.iter().any(|candidate| candidate.name == name)
            {
                candidates.push(DjangoFieldCandidate { name, ty: None });
            }
        }
    }

    Some(DjangoFieldStringAt {
        range: range?,
        uses: string.site.uses(),
        targets,
        candidates,
        is_argument,
        is_first,
    })
}

/// what `names`, a segment read on `model`, names
fn target<'db>(
    semantic: &SemanticModel<'db>,
    names: &django::SegmentNames<'db>,
    model: StaticClassLiteral<'db>,
) -> Option<DjangoFieldTarget<'db>> {
    let db = semantic.db();
    let field = |owner: StaticClassLiteral<'db>,
                 name: &Name,
                 reverse: bool,
                 spelling: Option<(Box<str>, Box<str>)>| {
        let (definition, ty) = django::field_declaration(db, owner, name)?;
        // a member spelled around the name is a method django adds, which isn't the field
        let is_method = spelling
            .as_ref()
            .is_some_and(|(prefix, _)| !prefix.is_empty());
        Some(DjangoFieldTarget {
            owner: owner.name(db).clone(),
            name: name.clone(),
            definitions: vec![ResolvedDefinition::Definition(definition)],
            ty: (!is_method).then_some(ty),
            null: (!is_method).then(|| django::field_is_null(db, definition)),
            reverse,
            spelling,
        })
    };
    let attribute = |owner: StaticClassLiteral<'db>, name: &Name| {
        let definitions = definitions_for_attribute_in_class_hierarchy(
            &ClassLiteral::Static(owner),
            semantic,
            name,
        );
        (!definitions.is_empty()).then(|| DjangoFieldTarget {
            owner: owner.name(db).clone(),
            name: name.clone(),
            definitions,
            ty: None,
            null: None,
            reverse: false,
            spelling: None,
        })
    };
    match names {
        django::SegmentNames::Field(name) => field(model, name, false, None),
        django::SegmentNames::Attname(name) => {
            field(model, name, false, Some(("".into(), "_id".into())))
        }
        django::SegmentNames::Spelled {
            field: name,
            prefix,
            suffix,
        } => field(model, name, false, Some((prefix.clone(), suffix.clone()))),
        django::SegmentNames::Reverse {
            source,
            field: Some(name),
        } => field(*source, name, true, None),
        django::SegmentNames::Attribute(name) => attribute(model, name),
        django::SegmentNames::Declared { class, name } => attribute(*class, name),
        django::SegmentNames::Reverse { field: None, .. }
        | django::SegmentNames::Lookup
        | django::SegmentNames::Undetermined
        | django::SegmentNames::Unknown => None,
    }
}

/// what holds a field string: a string literal, or the name of a keyword
#[derive(Clone, Copy)]
enum Holder<'a> {
    Literal(&'a ast::ExprStringLiteral),
    Keyword(&'a ast::Identifier),
    /// a name written where an argument of `arguments` goes, or, with no `name`, the place in
    /// them where nothing is written yet, at `range`, empty. completion reads it as the name of a
    /// keyword being written
    Argument {
        arguments: &'a ast::Arguments,
        name: Option<&'a ast::ExprName>,
        range: TextRange,
    },
}

impl Holder<'_> {
    /// the range of the literal, or of the name
    fn range(self) -> TextRange {
        match self {
            Holder::Literal(literal) => literal.range(),
            Holder::Keyword(name) => name.range(),
            Holder::Argument { range, .. } => range,
        }
    }
}

/// a field string found at a position, with what else completion asks of it
struct FoundString<'db> {
    string: FieldString<'db>,
    /// the values of the other strings of the list, call or dict a literal is an entry of, and
    /// the names of the other keywords of the call a keyword's name is written in
    siblings: Vec<Box<str>>,
    /// the queryset method the call reading the string calls, where a call reads it
    method: Option<BoundMethodType<'db>>,
    /// whether the string is the name of a keyword, or completion reads it as one
    is_keyword: bool,
    /// whether completion reads the string as the name of a keyword not yet followed by `=`
    is_argument: bool,
}

/// the field string whose literal, or keyword name, holds `offset`, found by asking the code
/// around it for the strings it reads. `completing`, the siblings of the string are given, and a
/// name written where an argument goes, or nothing yet, is read as the name of a keyword
fn field_string_at<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
    completing: bool,
) -> Option<FoundString<'db>> {
    let db = model.db();
    let parsed = parsed_module(db, model.program_file().python_file(db)).load(db);
    let tokens = parsed.tokens(db);
    // a position outside a string or a name has no need of the tree walk. a soft keyword, as
    // `type`, may be a keyword's name
    let in_name = tokens.at_offset(offset).any(|token| {
        matches!(token.kind(), TokenKind::String | TokenKind::Identifier)
            || token.kind().is_soft_keyword()
    });
    // where an argument starts, after `(` or `,`, a keyword may be written
    let at_argument = completing
        && !in_name
        && tokens[..tokens.partition_point(|token| token.end() <= offset)]
            .iter()
            .rev()
            .find(|token| !token.kind().is_trivia())
            .is_some_and(|token| matches!(token.kind(), TokenKind::Lpar | TokenKind::Comma));
    if !in_name && !at_argument {
        return None;
    }
    let covering = covering_node(parsed.syntax().into(), TextRange::empty(offset));
    let ancestors: Vec<AnyNodeRef<'_>> = covering.ancestors().collect();
    let (index, holder) = ancestors
        .iter()
        .enumerate()
        .find_map(|(index, node)| match node {
            AnyNodeRef::ExprStringLiteral(literal) => Some((index, Holder::Literal(literal))),
            AnyNodeRef::Keyword(ast::Keyword {
                arg: Some(name), ..
            }) if name.range().contains_inclusive(offset) => Some((index, Holder::Keyword(name))),
            AnyNodeRef::ExprName(name) if completing => match ancestors.get(index + 1) {
                Some(AnyNodeRef::Arguments(arguments))
                    if arguments.args.iter().any(|arg| arg.range() == name.range()) =>
                {
                    Some((
                        index,
                        Holder::Argument {
                            arguments,
                            name: Some(name),
                            range: name.range(),
                        },
                    ))
                }
                _ => None,
            },
            AnyNodeRef::Arguments(arguments) if index == 0 && at_argument => Some((
                index,
                Holder::Argument {
                    arguments,
                    name: None,
                    range: TextRange::empty(offset),
                },
            )),
            _ => None,
        })?;
    let only = Some(holder.range());
    // what is written so far, which completion reads in place of the probe's name
    let typed: Option<&str> = match holder {
        Holder::Literal(_) => None,
        Holder::Keyword(name) => completing.then_some(name.as_str()),
        Holder::Argument { name, .. } => Some(name.map_or("", |name| name.id.as_str())),
    };
    let siblings = || -> Vec<Box<str>> {
        if !completing {
            return Vec::new();
        }
        let keywords_of = |arguments: &ast::Arguments| {
            arguments
                .keywords
                .iter()
                .filter_map(|keyword| keyword.arg.as_ref())
                .filter(|name| name.range() != holder.range())
                .map(|name| Box::from(name.as_str()))
                .collect()
        };
        let literal = match holder {
            Holder::Literal(literal) => literal,
            Holder::Keyword(_) => {
                return match ancestors.get(index + 1) {
                    Some(AnyNodeRef::Arguments(arguments)) => keywords_of(arguments),
                    _ => Vec::new(),
                };
            }
            Holder::Argument { arguments, .. } => return keywords_of(arguments),
        };
        let entries: Vec<&ast::Expr> = match ancestors.get(index + 1) {
            Some(AnyNodeRef::ExprList(list)) => list.elts.iter().collect(),
            Some(AnyNodeRef::ExprTuple(tuple)) => tuple.elts.iter().collect(),
            Some(AnyNodeRef::ExprSet(set)) => set.elts.iter().collect(),
            Some(AnyNodeRef::Arguments(arguments)) => arguments.args.iter().collect(),
            Some(AnyNodeRef::ExprDict(dict)) => dict
                .items
                .iter()
                .filter_map(|item| item.key.as_ref())
                .collect(),
            _ => Vec::new(),
        };
        entries
            .into_iter()
            .filter_map(ast::Expr::as_string_literal_expr)
            .filter(|entry| entry.range() != literal.range())
            .map(|entry| Box::from(entry.value.to_str()))
            .collect()
    };
    let found = |strings: Vec<FieldString<'db>>, method: Option<BoundMethodType<'db>>| {
        let mut string = strings
            .into_iter()
            .find(|string| Some(string.literal) == only)?;
        if let Some(typed) = typed {
            string.value = typed.into();
            string.text_start = Some(holder.range().start());
        }
        Some(FoundString {
            string,
            siblings: siblings(),
            method,
            is_keyword: !matches!(holder, Holder::Literal(_)),
            is_argument: matches!(holder, Holder::Argument { .. }),
        })
    };
    let env = model.program_environment();
    let expression_type = |expression: &ast::Expr| expression.inferred_type(model);

    let mut outwards = ancestors[index + 1..].iter();
    while let Some(node) = outwards.next() {
        match node {
            AnyNodeRef::ExprCall(call) => {
                let Some(callee) = call.func.inferred_type(model) else {
                    continue;
                };
                let methods = match callee {
                    Type::Union(union) => union.elements(db).to_vec(),
                    callee => vec![callee],
                };
                // a keyword being completed is read under a name every model has, so that what
                // is typed so far, which may name an annotation of the queryset's, doesn't
                // decide whether a keyword written there names a field
                let probe = typed
                    .map(|_| keyword_probe(ast::Expr::Call((*call).clone()), holder))
                    .and_then(ast::Expr::call_expr);
                for method in methods {
                    let Type::BoundMethod(method) = method else {
                        continue;
                    };
                    let strings = match holder {
                        Holder::Literal(_) => django::queryset_call_field_strings(
                            db,
                            &env,
                            method,
                            call,
                            &expression_type,
                            only,
                        ),
                        Holder::Keyword(_) | Holder::Argument { .. } => {
                            django::queryset_call_field_keywords(
                                db,
                                &env,
                                method,
                                probe.as_ref().unwrap_or(call),
                                &expression_type,
                                only,
                            )
                        }
                    };
                    if let Some(string) = found(strings, Some(method)) {
                        return Some(string);
                    }
                }
            }
            AnyNodeRef::StmtAssign(ast::StmtAssign { targets, value, .. }) => {
                let [ast::Expr::Name(name)] = targets.as_slice() else {
                    return None;
                };
                let class = body_class(model, outwards.as_slice())?;
                let probe = typed.map(|_| keyword_probe((**value).clone(), holder));
                let value = probe.as_ref().unwrap_or(&**value);
                return found(
                    class_attribute_strings(model, class, outwards.as_slice(), name, value, only),
                    None,
                );
            }
            AnyNodeRef::StmtAnnAssign(ast::StmtAnnAssign {
                target,
                value: Some(value),
                ..
            }) => {
                let ast::Expr::Name(name) = &**target else {
                    return None;
                };
                let class = body_class(model, outwards.as_slice())?;
                let probe = typed.map(|_| keyword_probe((**value).clone(), holder));
                let value = probe.as_ref().unwrap_or(&**value);
                return found(
                    class_attribute_strings(model, class, outwards.as_slice(), name, value, only),
                    None,
                );
            }
            // a string reaches no code beyond the statement holding it
            node if node.is_statement() => return None,
            _ => {}
        }
    }
    None
}

/// `expr`, with the name or keyword `holder` holds within it read as a keyword named `pk`: a name
/// written where an argument goes is that keyword's name, its value the name itself, and a place
/// where nothing is written yet holds the keyword with `None` for its value
fn keyword_probe(mut expr: ast::Expr, holder: Holder<'_>) -> ast::Expr {
    struct Probe {
        holder_range: TextRange,
        arguments: Option<TextRange>,
    }
    impl Transformer for Probe {
        fn visit_arguments(&self, arguments: &mut ast::Arguments) {
            walk_arguments(self, arguments);
            if self.arguments != Some(arguments.range()) {
                for keyword in &mut arguments.keywords {
                    if let Some(name) = &mut keyword.arg
                        && name.range() == self.holder_range
                    {
                        name.id = Name::new_static("pk");
                    }
                }
                return;
            }
            let value = match arguments
                .args
                .iter()
                .position(|arg| arg.range() == self.holder_range)
            {
                Some(position) => arguments.args.remove(position),
                None => ast::Expr::NoneLiteral(ast::ExprNoneLiteral {
                    range: self.holder_range,
                    node_index: ast::AtomicNodeIndex::NONE,
                }),
            };
            let at = arguments
                .keywords
                .iter()
                .position(|keyword| keyword.start() > self.holder_range.start())
                .unwrap_or(arguments.keywords.len());
            arguments.keywords.insert(
                at,
                ast::Keyword {
                    range: self.holder_range,
                    node_index: ast::AtomicNodeIndex::NONE,
                    arg: Some(ast::Identifier::new("pk", self.holder_range)),
                    key: ast::KeywordKey::Bare,
                    value,
                },
            );
        }
    }
    let probe = Probe {
        holder_range: holder.range(),
        arguments: match holder {
            Holder::Argument { arguments, .. } => Some(arguments.range()),
            Holder::Literal(_) | Holder::Keyword(_) => None,
        },
    };
    probe.visit_expr(&mut expr);
    expr
}

/// the field strings of the class body binding `name` to `value`, `class` the class whose body
/// it is and `outwards` the nodes enclosing its statement
fn class_attribute_strings<'db>(
    model: &SemanticModel<'db>,
    class: (StaticClassLiteral<'db>, usize),
    outwards: &[AnyNodeRef<'_>],
    name: &ast::ExprName,
    value: &ast::Expr,
    only: Option<TextRange>,
) -> Vec<FieldString<'db>> {
    let db = model.db();
    let (class, at) = class;
    // a nested `Meta` is read for the class whose body declares it
    let enclosing = if class.name(db) == "Meta" {
        body_class(model, &outwards[at + 1..]).map(|(enclosing, _)| enclosing)
    } else {
        None
    };
    let expression_type = |expression: &ast::Expr| expression.inferred_type(model);
    django::class_attribute_field_strings(
        db,
        &model.program_environment(),
        class,
        enclosing,
        name.id.as_str(),
        value,
        &expression_type,
        only,
    )
}

/// the class whose body the statement `outwards` encloses is in, with its position among them:
/// the first class statement outwards, past the compound statements of that body. `None` where
/// a function or a lambda comes first
fn body_class<'db>(
    model: &SemanticModel<'db>,
    outwards: &[AnyNodeRef<'_>],
) -> Option<(StaticClassLiteral<'db>, usize)> {
    let db = model.db();
    for (index, node) in outwards.iter().enumerate() {
        match node {
            AnyNodeRef::StmtClassDef(class) => {
                let definition =
                    semantic_index(db, model.program_file()).expect_single_definition(db, *class);
                return Some((original_class_type(db, definition)?.as_static()?, index));
            }
            AnyNodeRef::StmtIf(_)
            | AnyNodeRef::ElifElseClause(_)
            | AnyNodeRef::StmtTry(_)
            | AnyNodeRef::ExceptHandlerExceptHandler(_)
            | AnyNodeRef::StmtWith(_)
            | AnyNodeRef::StmtFor(_)
            | AnyNodeRef::StmtWhile(_)
            | AnyNodeRef::StmtMatch(_)
            | AnyNodeRef::MatchCase(_) => {}
            _ => return None,
        }
    }
    None
}
