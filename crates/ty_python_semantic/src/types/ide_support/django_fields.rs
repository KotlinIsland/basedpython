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
use ruff_python_ast::{self as ast, AnyNodeRef};
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashSet;
use ty_python_core::semantic_index;

use super::definitions_for_attribute_in_class_hierarchy;
use crate::types::dedicated::django::{self, FieldString};
use crate::types::infer::original_class_type;
use crate::types::{ClassLiteral, StaticClassLiteral, Type};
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

/// [`django_field_string_at`], with the fields the segment at `offset` may be completed to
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
    let (string, siblings) = field_string_at(model, offset, with_candidates)?;
    // the names the other entries of its list give are left out of a first segment
    let siblings: FxHashSet<&str> = siblings.iter().map(|sibling| &**sibling).collect();
    let no_siblings = FxHashSet::default();
    // a position on the string's prefix or opening quotes is before its value
    let within = offset.checked_sub(string.text_start?)?.to_usize();
    if within > string.value.len() {
        return None;
    }

    let mut range = None;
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
        range = range.or_else(|| string.source_range(&span));
        if let Some(names) = names
            && let Some(target) = target(model, names, segment_model)
        {
            targets.push(target);
        }
        if with_candidates && !matches!(names, Some(django::SegmentNames::Lookup)) {
            let taken = if first { &siblings } else { &no_siblings };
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
                if !candidates.iter().any(|candidate| candidate.name == name) {
                    candidates.push(DjangoFieldCandidate { name, ty });
                }
            }
        }
    }

    Some(DjangoFieldStringAt {
        range: range?,
        uses: string.site.uses(),
        targets,
        candidates,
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
}

/// the field string whose literal, or keyword name, holds `offset`, found by asking the code
/// around it for the strings it reads, and, `with_siblings`, the values of the other strings of
/// the list, call or dict a literal is an entry of
fn field_string_at<'db>(
    model: &SemanticModel<'db>,
    offset: TextSize,
    with_siblings: bool,
) -> Option<(FieldString<'db>, Vec<Box<str>>)> {
    let db = model.db();
    let parsed = parsed_module(db, model.program_file().python_file(db)).load(db);
    // a position outside a string or a name has no need of the tree walk. a soft keyword, as
    // `type`, may be a keyword's name
    if !parsed.tokens(db).at_offset(offset).any(|token| {
        matches!(token.kind(), TokenKind::String | TokenKind::Identifier)
            || token.kind().is_soft_keyword()
    }) {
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
            _ => None,
        })?;
    let only = Some(match holder {
        Holder::Literal(literal) => literal.range(),
        Holder::Keyword(name) => name.range(),
    });
    let siblings = || {
        let Holder::Literal(literal) = holder else {
            return Vec::new();
        };
        if !with_siblings {
            return Vec::new();
        }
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
    let find = |strings: Vec<FieldString<'db>>| {
        let string = strings
            .into_iter()
            .find(|string| Some(string.literal) == only)?;
        Some((string, siblings()))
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
                for method in methods {
                    let Type::BoundMethod(method) = method else {
                        continue;
                    };
                    let read = match holder {
                        Holder::Literal(_) => django::queryset_call_field_strings,
                        Holder::Keyword(_) => django::queryset_call_field_keywords,
                    };
                    if let Some(string) = find(read(db, &env, method, call, &expression_type, only))
                    {
                        return Some(string);
                    }
                }
            }
            AnyNodeRef::StmtAssign(ast::StmtAssign { targets, value, .. }) => {
                let [ast::Expr::Name(name)] = targets.as_slice() else {
                    return None;
                };
                let class = body_class(model, outwards.as_slice())?;
                return find(class_attribute_strings(
                    model,
                    class,
                    outwards.as_slice(),
                    name,
                    value,
                    only,
                ));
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
                return find(class_attribute_strings(
                    model,
                    class,
                    outwards.as_slice(),
                    name,
                    value,
                    only,
                ));
            }
            // a string reaches no code beyond the statement holding it
            node if node.is_statement() => return None,
            _ => {}
        }
    }
    None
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
