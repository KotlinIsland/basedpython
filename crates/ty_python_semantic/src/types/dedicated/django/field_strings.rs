//! strings that name a model's fields
//!
//! django, its admin, drf, django-filter and neapolitan all take a model's fields by name, as
//! plain strings: `fields = ["title"]` in a view or a form, `ordering = ["-published"]` in a
//! model's `Meta`, `order_by("title")` or `F("title")` in a query. to python each is a `str`,
//! and what makes it a field is the code that reads it: the class whose attribute it is, or the
//! method it is given to, known by where that is defined rather than by how it is spelled
//!
//! a [`FieldString`] is one such string with what reads it and the models it is read against,
//! and [`FieldString::read`] reads it segment by segment against one of them. the checker reports
//! what that reading refuses, and the editor answers completion, go to definition, hover,
//! references and rename from the very same reading

use std::ops::Range;

use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::visitor::{Visitor, walk_expr};
use ruff_python_ast::{self as ast};
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use super::lookups::field_answers;
use super::{
    AddedNamesRead, KeywordRead, MetaFieldsDeclarer, QuerysetMethodKind, RelationPathFailure,
    SourceString, UpdateTarget, added_names, added_names_read, django_queryset_method,
    expression_string_sources, fields_checked_entries, fieldsets_checked_entries,
    fieldsets_form_entries, is_method_own_keyword, list_or_tuple_elements,
    manager_queryset_is_plain, prefetch_lookup, queryset_call_keywords,
    queryset_or_manager_lookup_models, resolve_create_kwarg, resolve_prefetch_related,
    resolve_select_related, resolve_update_kwarg, resolves_added_name, walk_prefetch,
};
use super::{
    AdminMiss, AdminOption, ClassStrings, FieldResolution, LocalField, LocalFieldsOption,
    LookupField, SegmentNames, Unreadable, WalkedSegment, abstract_meta_readers,
    admin_registered_models, class_strings, drf_view_model, field_ref,
    field_spelled_member_declaration, has_base_named, instance_static_class,
    is_checked_model_admin, is_meta_fields_entry_valid, is_model, is_registered_model,
    many_to_many_with_own_through, member_definer_is_djangos, member_definer_module,
    meta_fields_declarer, meta_model, metaclass_has_base_named, model_class, own_binding,
    property_constructor_parameters, queryset_or_manager_model, resolve_local_field, walk_lookup,
};
use super::{PathEnd, collect_q_lookup_keywords, field_class_key, is_q_instance};
use crate::Db;
use crate::place::Place;
use crate::types::class::CodeGeneratorKind;
use crate::types::{
    BoundMethodType, ClassBase, ClassLiteral, KnownClass, ProgramEnvironment, StaticClassLiteral,
    Type,
};
use ty_module_resolver::file_to_module;
use ty_python_core::definition::{DefinitionKind, DefinitionState};
use ty_python_core::{Truthiness, place_table, use_def_map};

/// the code that reads a string naming fields
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum FieldSite {
    /// a model's `Meta.ordering`
    ModelOrdering,
    /// a model's `Meta.indexes`, `Meta.unique_together` or `Meta.constraints`
    ModelLocalFields(LocalFieldsOption),
    /// a name an expression or a condition of a model's `Meta.indexes` or `Meta.constraints`
    /// refers to
    ModelExpressionReference(ExpressionOption),
    /// a model form's `Meta.fields`
    ModelFormFields,
    /// a model form's `Meta.exclude`
    ModelFormExclude,
    /// a drf model serializer's `Meta.fields`
    SerializerFields,
    /// a drf model serializer's `Meta.exclude`
    SerializerExclude,
    /// the `fields` of django's `CreateView` and `UpdateView`
    EditViewFields,
    /// an option of a `ModelAdmin`
    Admin(AdminOption),
    /// a django-filter `FilterSet`'s `Meta.fields`
    FilterSetFields,
    /// a django-filter `FilterSet`'s `Meta.exclude`
    FilterSetExclude,
    /// a drf view's `ordering_fields`
    DrfOrderingFields,
    /// a drf view's `filterset_fields`
    DrfFiltersetFields,
    /// a drf view's `search_fields`
    DrfSearchFields,
    /// a neapolitan `CRUDView`'s `fields`
    CrudFields,
    /// a neapolitan `CRUDView`'s `filterset_fields`
    CrudFiltersetFields,
    /// a neapolitan `CRUDView`'s `lookup_field`
    CrudLookupField,
    /// a positional argument of `order_by()`, `values()`, `only()` and the like
    QuerysetFieldNames,
    /// a keyword of `filter()` and the like, of a `Q` given to one, or a key of a dict unpacked
    /// into its keywords
    QuerysetLookup,
    /// a keyword of `create()`
    QuerysetCreate,
    /// a keyword of `update()`
    QuerysetUpdate,
    /// a relation `select_related()` joins
    QuerysetSelectRelated,
    /// a lookup `prefetch_related()` prefetches
    QuerysetPrefetchRelated,
    /// a field `bulk_update()` sets
    QuerysetBulkUpdate,
    /// a key of the `defaults` or `create_defaults` `get_or_create()` and `update_or_create()`
    /// create a row with
    QuerysetDefaults,
    /// a field of the `update_fields` `bulk_create()` updates a conflicting row on
    QuerysetConflictUpdate,
    /// a field of the `unique_fields` `bulk_create()` tells a conflict by
    QuerysetConflictUnique,
    /// the `field_name` `in_bulk()` keys the rows by
    QuerysetInBulk,
    /// the field `dates()` or `datetimes()` truncates
    QuerysetDates,
    /// the name of an `F()` given to a queryset method
    Expression,
    /// the name of an `OuterRef()` of a subquery given to a queryset method
    OuterReference,
}

impl FieldSite {
    /// what the code reading the string does with the field, as a hover says it
    pub(in crate::types) fn uses(self) -> &'static str {
        match self {
            Self::ModelOrdering => "orders the model's rows by default",
            Self::ModelLocalFields(LocalFieldsOption::Indexes) => "a column of an index",
            Self::ModelLocalFields(LocalFieldsOption::UniqueTogether) => {
                "unique together with the others"
            }
            Self::ModelLocalFields(LocalFieldsOption::Constraints) => "a column of a constraint",
            Self::ModelExpressionReference(ExpressionOption::Indexes) => {
                "a field an index's expression reads"
            }
            Self::ModelExpressionReference(ExpressionOption::Constraints) => {
                "a field a constraint's expression or condition reads"
            }
            Self::ModelFormFields => "a field of the form",
            Self::ModelFormExclude => "left out of the form",
            Self::SerializerFields => "a field of the serializer",
            Self::SerializerExclude => "left out of the serializer",
            Self::EditViewFields => "a field of the form the view makes",
            Self::Admin(option) => option.uses(),
            Self::FilterSetFields => "a filter of the filterset",
            Self::FilterSetExclude => "left out of the filterset",
            Self::DrfOrderingFields => "a field the list may be ordered by",
            Self::DrfFiltersetFields => "a field the list may be filtered by",
            Self::DrfSearchFields => "a field the list is searched on",
            Self::CrudFields => "a form input, a list column and a detail row",
            Self::CrudFiltersetFields => "a filter of the list page",
            Self::CrudLookupField => "the field an object's urls look it up by",
            Self::QuerysetFieldNames => "a field the query reads",
            Self::QuerysetLookup => "a lookup of the query",
            Self::QuerysetCreate => "a field the row is created with",
            Self::QuerysetUpdate => "a field the update sets",
            Self::QuerysetSelectRelated => "a relation the query joins",
            Self::QuerysetPrefetchRelated => "a relation the query prefetches",
            Self::QuerysetBulkUpdate => "a field the update sets",
            Self::QuerysetDefaults => "a field the row is created with",
            Self::QuerysetConflictUpdate => "a field a conflicting row is updated on",
            Self::QuerysetConflictUnique => "a field a conflict is told by",
            Self::QuerysetInBulk => "the field the rows are keyed by",
            Self::QuerysetDates => "the field the dates are read from",
            Self::Expression => "a field the expression reads",
            Self::OuterReference => "a field of the query outside the subquery",
        }
    }
}

impl AdminOption {
    fn uses(self) -> &'static str {
        match self {
            Self::ListDisplay => "a column of the change list",
            Self::ListFilter => "a filter of the change list",
            Self::SearchFields => "a field the change list is searched on",
            Self::ReadonlyFields => "shown read-only on the change form",
            Self::ListEditable => "editable on the change list",
            Self::ListSelectRelated => "a relation the change list selects",
            Self::Ordering => "orders the change list",
            Self::DateHierarchy => "the change list's date drill-down",
            Self::RawIdFields => "an id input on the change form",
            Self::AutocompleteFields => "an autocomplete input on the change form",
            Self::FilterHorizontal | Self::FilterVertical => "a filtered select on the change form",
            Self::RadioFields => "radio buttons on the change form",
            Self::PrepopulatedFields => "prepopulated on the change form",
            Self::ListDisplayLinks => "a link to the change form on the change list",
            Self::Fields | Self::Fieldsets => "a field of the change form",
        }
    }
}

/// how a string's text is read as a field, which differs by what reads it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum FieldReading<'db> {
    /// a lookup: fields through relations, then the lookups and transforms of the last
    Lookup,
    /// an ordering: a leading `-` orders descending and `?` alone at random, the rest is a lookup
    Ordering,
    /// an entry of an expression's `OrderByList`: a leading `-` orders descending, the rest is
    /// the name of an `F()`
    ExpressionOrdering,
    /// a field name of `values()` and the like, which take no ordering prefix: a lookup
    FieldName,
    /// a field `only()` or `defer()` loads or defers: fields through relations, a lookup or a
    /// transform after a field that is no relation refused
    LoadedField,
    /// drf's `SearchFilter`: a leading `^`, `=`, `@` or `$` picks the lookup, the rest is one
    Search,
    /// a serializer's `Meta.fields` or `Meta.exclude`: an attribute of the model, or a field
    /// `declaring` declares itself
    MetaFields { declaring: StaticClassLiteral<'db> },
    /// a field of a model form, as `ModelFormMetaclass` reads it: a forward field of the model,
    /// by its name, or a field the form `declared` declares
    FormField {
        declared: Option<StaticClassLiteral<'db>>,
    },
    /// a name `Model._check_local_fields` reads, `descending` where a leading `-` may order it
    LocalField { descending: bool },
    /// a name an index's or a constraint's expression refers to, which django's checks read by
    /// its first segment as `Model._check_local_fields` does, `ordered` where it is an entry of an
    /// `OrderByList`, which reads a leading `-` as descending
    ExpressionReference {
        option: ExpressionOption,
        ordered: bool,
    },
    /// an option of `admin`, read as django's admin checks read it
    Admin {
        option: AdminOption,
        admin: StaticClassLiteral<'db>,
        /// for `fields` and `fieldsets`, whether `ModelAdminChecks._check_field_spec` reads the
        /// entry: for `fields`, as it does where the option holds field names alone, none twice
        /// (see [`fields_checked_entries`])
        entrywise: bool,
        /// for `fields` and `fieldsets`, whether `ModelAdmin.get_form` certainly hands the entry
        /// to `modelform_factory`
        form: bool,
    },
    /// neapolitan's `lookup_field`: a lookup `get_object` filters with, and an attribute
    /// `get_context_data` reads off the object it finds
    ObjectLookup,
    /// django-filter's `get_field_parts`: names `Options.get_field` knows, through relations.
    /// a name `declared` declares a filter of may stand in for a field
    FilterPath {
        declared: Option<StaticClassLiteral<'db>>,
    },
    /// a `select_related()` path: forward relations that are foreign keys or one-to-one fields
    SelectRelated,
    /// a `prefetch_related()` lookup: attributes of the rows, through relations
    PrefetchRelated,
    /// a name `bulk_update()` reads with `Options.get_field`, which must be a concrete field
    ConcreteField,
    /// a name `Options.get_field` reads, `pk` aside, as `in_bulk()` reads its `field_name`
    GetField,
    /// a key `_extract_model_params` reads for a row `get_or_create()` creates: a name
    /// `Options.get_field` knows, or a property with a setter
    ModelParam,
    /// a keyword of `create()`, read as the check reads it (see [`resolve_create_kwarg`]): a field
    /// of the model, `pk`, or an attname
    CreateKeyword,
    /// the field `dates()` or `datetimes()` reads as an `F()` and truncates, which must be a
    /// date field, or for `datetimes()` a datetime field
    DateField { datetime: bool },
}

/// a string literal that names fields of a model, with what reads it. the name of a keyword
/// naming them, `place__icontains` in `filter(place__icontains="a")`, is read as one too
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) struct FieldString<'db> {
    pub(in crate::types) site: FieldSite,
    /// the attribute or method the string is given to, as a diagnostic names it
    pub(in crate::types) owner: Name,
    /// the whole literal, quotes and all, or the keyword's name
    pub(in crate::types) literal: TextRange,
    /// the string's value
    pub(in crate::types) value: Box<str>,
    /// where the value's text starts in the source, where its every character is written as
    /// itself: `None` for a literal of several parts or with escapes, whose segments have no
    /// range of their own
    pub(in crate::types) text_start: Option<TextSize>,
    /// the models it is read against
    pub(in crate::types) models: SmallVec<[StaticClassLiteral<'db>; 1]>,
    pub(in crate::types) reading: FieldReading<'db>,
    /// whether what the reading refuses is an error: django drops an entry of a model form's
    /// `Meta.exclude` it can't resolve, for one
    pub(in crate::types) checked: bool,
}

/// a field string read against one model
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) struct FieldPath<'db> {
    /// the segments the reading reached, each with its range within the value
    pub(in crate::types) segments: Vec<(Range<usize>, WalkedSegment<'db>)>,
    /// what the code reading the string refuses about it, where it certainly does
    pub(in crate::types) failure: Option<FieldFailure>,
}

/// why the code reading a field string refuses it
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::types) enum FieldFailure {
    /// `segment` names no field of `model`
    Unknown { model: Box<str>, segment: Box<str> },
    /// see [`FieldResolution::UnsupportedLookup`]
    UnsupportedLookup { lookups: Box<str>, field: Box<str> },
    /// see [`FieldResolution::JoinNotPermitted`]
    JoinNotPermitted { segment: Box<str>, field: Box<str> },
    /// `name` is a many-to-many field of `model`, which the option can't name
    ManyToMany { model: Box<str>, name: Box<str> },
    /// `path` goes on from a relation of `model` to a field of the model it points at, which a
    /// constraint can't refer to
    Joined { model: Box<str>, path: Box<str> },
    /// django's admin checks refuse the entry
    Admin(AdminMiss),
    /// `name` is a lookup on `model` but no attribute of its instances, which the code reading
    /// it reads with `getattr`
    NotAttribute { model: Box<str>, name: Box<str> },
    /// `segment` is a field of `model` that `select_related()` can't follow
    NotFollowable { model: Box<str>, segment: Box<str> },
    /// `segment` names no attribute of `model` a prefetch can follow
    NoAttribute { model: Box<str>, segment: Box<str> },
    /// `segment` of `model` is a many-to-many field or a reverse relation, which isn't concrete
    NotConcrete { model: Box<str>, segment: Box<str> },
    /// `name` of `model` is a field that isn't editable, which a model form can't name
    NotEditable { model: Box<str>, name: Box<str> },
    /// `name` of `model` is a field that is no relation, which the code reading it can't follow to
    /// `next`
    NotRelation {
        model: Box<str>,
        name: Box<str>,
        next: Box<str>,
    },
    /// `name` of `model` is no field of the `kind` the code reading it truncates
    NotDate {
        model: Box<str>,
        name: Box<str>,
        kind: &'static str,
    },
}

impl<'db> FieldString<'db> {
    /// the range in the source of `span`, a range within the value, where the value's text is
    /// its source's
    pub(in crate::types) fn source_range(&self, span: &Range<usize>) -> Option<TextRange> {
        let start = self.text_start?;
        Some(TextRange::new(
            start + TextSize::try_from(span.start).ok()?,
            start + TextSize::try_from(span.end).ok()?,
        ))
    }

    /// whether the reading of the string takes `value`, read against `model`, or a path that goes
    /// on from it through a relation to a model not among `visited`. a last segment the reading
    /// lets through only because what its model has can't be told is not taken
    fn takes(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        model: StaticClassLiteral<'db>,
        value: &str,
        visited: &mut FxHashSet<StaticClassLiteral<'db>>,
    ) -> bool {
        let with_value = |value: &str| FieldString {
            value: value.into(),
            ..self.clone()
        };
        let last = value.matches("__").count();
        let read = with_value(value).read(db, env, model);
        let names = read
            .segments
            .iter()
            .find(|(_, segment)| segment.index == last)
            .map(|(_, segment)| &segment.names);
        if matches!(
            names,
            None | Some(SegmentNames::Unknown | SegmentNames::Undetermined)
        ) {
            return false;
        }
        if read.failure.is_none() {
            return true;
        }
        let next = last + 1;
        let further = with_value(&format!("{value}__")).read(db, env, model);
        let Some((_, through)) = further
            .segments
            .iter()
            .find(|(_, segment)| segment.index == next)
        else {
            return false;
        };
        if through.names == SegmentNames::Lookup || !visited.insert(through.model) {
            return false;
        }
        super::segment_names(db, env, through.model)
            .iter()
            .any(|name| self.takes(db, env, model, &format!("{value}__{name}"), visited))
    }

    /// read the string against `model`, as the code reading it does
    pub(in crate::types) fn read(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
        model: StaticClassLiteral<'db>,
    ) -> FieldPath<'db> {
        let value = &*self.value;
        let end = self.path_end();
        match self.reading {
            FieldReading::Lookup => lookup_path(db, env, model, value, 0, end),
            FieldReading::ObjectLookup => {
                let mut read = lookup_path(db, env, model, value, 0, end);
                if read.failure.is_none() && !has_attribute(db, env, model, value) {
                    read.failure = Some(FieldFailure::NotAttribute {
                        model: model.name(db).as_str().into(),
                        name: value.into(),
                    });
                }
                read
            }
            FieldReading::Ordering => {
                if value == "?" {
                    return FieldPath::nothing();
                }
                let path = value.strip_prefix('-').unwrap_or(value);
                lookup_path(db, env, model, path, value.len() - path.len(), end)
            }
            FieldReading::ExpressionOrdering => {
                let path = self.path();
                lookup_path(db, env, model, path, value.len() - path.len(), end)
            }
            FieldReading::FieldName => lookup_path(db, env, model, value, 0, end),
            FieldReading::LoadedField => {
                let mut read = lookup_path(db, env, model, value, 0, end);
                if read.failure.is_none() {
                    read.failure = loaded_field_failure(db, env, &read, value);
                }
                read
            }
            FieldReading::Search => {
                let path = value.strip_prefix(['^', '=', '@', '$']).unwrap_or(value);
                if path.is_empty() {
                    return FieldPath::nothing();
                }
                lookup_path(db, env, model, path, value.len() - path.len(), end)
            }
            FieldReading::MetaFields { declaring } => {
                let field = field_ref(db, env, model, value);
                let names = if let Some(field) = &field
                    && field.attname_of.is_none()
                {
                    SegmentNames::Field(Name::new(value))
                } else if let Some(relation) = field.and_then(|field| field.attname_of)
                    && model
                        .fields(db, None, CodeGeneratorKind::Django)
                        .contains_key(&relation)
                {
                    // the attname, which the serializer reads as the attribute django adds
                    SegmentNames::Attname(relation)
                } else if let Some(spelled) = spelled_member(db, env, model, value) {
                    spelled
                } else if has_attribute(db, env, model, value) {
                    SegmentNames::Attribute(Name::new(value))
                } else if class_binds(db, declaring, value) {
                    SegmentNames::Declared {
                        class: declaring,
                        name: Name::new(value),
                    }
                } else {
                    SegmentNames::Unknown
                };
                let failure = (!is_meta_fields_entry_valid(db, env, model, declaring, value))
                    .then(|| FieldFailure::unknown(db, model, value));
                FieldPath::single(model, names, 0..value.len(), failure)
            }
            FieldReading::FormField { declared } => {
                // `fields_for_model` refuses a field that isn't editable before it reads the
                // fields the form declares
                if field_is_editable(db, model, value) == Some(false) {
                    return FieldPath::single(
                        model,
                        SegmentNames::Field(Name::new(value)),
                        0..value.len(),
                        Some(FieldFailure::NotEditable {
                            model: model.name(db).as_str().into(),
                            name: value.into(),
                        }),
                    );
                }
                let (mut names, mut refused) = form_field(db, env, model, value);
                if refused && let Some(form) = declared {
                    match form_declares(db, env, form, value) {
                        Some(true) => {
                            names = SegmentNames::Declared {
                                class: form,
                                name: Name::new(value),
                            };
                            refused = false;
                        }
                        // a binding that can't be read may declare it
                        None => refused = false,
                        Some(false) => {}
                    }
                }
                let failure = refused.then(|| FieldFailure::unknown(db, model, value));
                FieldPath::single(model, names, 0..value.len(), failure)
            }
            FieldReading::LocalField { descending } => {
                let name = if descending {
                    value.strip_prefix('-').unwrap_or(value)
                } else {
                    value
                };
                let span = value.len() - name.len()..value.len();
                let (names, failure) = match resolve_local_field(db, env, model, name) {
                    LocalField::Found => (lookup_names(db, env, model, name), None),
                    LocalField::ManyToMany => (
                        SegmentNames::Field(Name::new(name)),
                        Some(FieldFailure::ManyToMany {
                            model: model.name(db).as_str().into(),
                            name: name.into(),
                        }),
                    ),
                    LocalField::Unknown => (
                        lookup_names(db, env, model, name),
                        Some(FieldFailure::unknown(db, model, name)),
                    ),
                };
                FieldPath::single(model, names, span, failure)
            }
            FieldReading::ExpressionReference { option, .. } => {
                let path = self.path();
                let (name, rest) = path
                    .split_once("__")
                    .map_or((path, None), |(name, rest)| (name, Some(rest)));
                // `BaseConstraint._check_references` leaves out `pk`, which `Options.get_field`
                // doesn't know
                if option == ExpressionOption::Constraints && name == "pk" {
                    return FieldPath::nothing();
                }
                let start = value.len() - path.len();
                let (names, failure) = match resolve_local_field(db, env, model, name) {
                    LocalField::Found => {
                        let joined = match (option, rest) {
                            (ExpressionOption::Constraints, Some(rest)) => {
                                joined_failure(db, env, model, name, rest, path)
                            }
                            _ => None,
                        };
                        (lookup_names(db, env, model, name), joined)
                    }
                    LocalField::ManyToMany => (
                        SegmentNames::Field(Name::new(name)),
                        Some(FieldFailure::ManyToMany {
                            model: model.name(db).as_str().into(),
                            name: name.into(),
                        }),
                    ),
                    LocalField::Unknown => (
                        lookup_names(db, env, model, name),
                        Some(FieldFailure::unknown(db, model, name)),
                    ),
                };
                FieldPath::single(model, names, start..start + name.len(), failure)
            }
            FieldReading::Admin {
                option,
                admin,
                entrywise,
                form,
            } => {
                let path = match option {
                    AdminOption::SearchFields => value.strip_prefix(['^', '=', '@']),
                    AdminOption::Ordering => value.strip_prefix('-'),
                    _ => None,
                }
                .unwrap_or(value);
                let mut read = if path.is_empty() || path == "?" {
                    FieldPath::nothing()
                } else {
                    lookup_path(db, env, model, path, value.len() - path.len(), end)
                };
                // `list_display` and `readonly_fields` take an attribute of the model's as well, and
                // `list_display_links`, `fields` and `fieldsets` an entry of one of them
                if matches!(
                    option,
                    AdminOption::ListDisplay
                        | AdminOption::ReadonlyFields
                        | AdminOption::ListDisplayLinks
                        | AdminOption::Fields
                        | AdminOption::Fieldsets
                ) && let [(_, segment)] = read.segments.as_mut_slice()
                    && segment.names == SegmentNames::Unknown
                    && has_attribute(db, env, model, path)
                {
                    segment.names = spelled_member(db, env, model, path)
                        .unwrap_or_else(|| SegmentNames::Attribute(Name::new(path)));
                }
                read.failure = match option {
                    AdminOption::Fields | AdminOption::Fieldsets => {
                        let spec_failure = if !entrywise {
                            None
                        } else if option == AdminOption::Fields {
                            admin_fields_through_failure(db, env, admin, model, value)
                        } else {
                            admin_field_spec_failure(db, env, admin, model, value)
                        };
                        spec_failure.or_else(|| {
                            form.then(|| {
                                admin_form_field_failure(db, env, option, admin, model, value)
                            })
                            .flatten()
                        })
                    }
                    _ => option
                        .miss(db, env, admin, model, value)
                        .map(FieldFailure::Admin),
                };
                read
            }
            FieldReading::SelectRelated => {
                let mut read = lookup_path(db, env, model, value, 0, end);
                read.failure =
                    resolve_select_related(db, env, model, value).map(|failure| match failure {
                        RelationPathFailure::Unknown { model, segment } => {
                            FieldFailure::Unknown { model, segment }
                        }
                        RelationPathFailure::NotFollowable { model, segment } => {
                            FieldFailure::NotFollowable { model, segment }
                        }
                    });
                read
            }
            FieldReading::PrefetchRelated => {
                let spans = segment_spans(value, 0);
                let failure = match resolve_prefetch_related(db, env, model, value) {
                    Some(RelationPathFailure::Unknown { model, segment }) => {
                        Some(FieldFailure::NoAttribute { model, segment })
                    }
                    Some(RelationPathFailure::NotFollowable { .. }) | None => None,
                };
                FieldPath {
                    segments: walk_prefetch(db, env, model, value)
                        .into_iter()
                        .filter_map(|segment| Some((spans.get(segment.index)?.clone(), segment)))
                        .collect(),
                    failure,
                }
            }
            FieldReading::ConcreteField => {
                let mut read = lookup_path(db, env, model, value, 0, end);
                read.failure = match resolve_update_kwarg(db, env, model, value) {
                    UpdateTarget::NotConcrete { model, segment } => {
                        Some(FieldFailure::NotConcrete { model, segment })
                    }
                    UpdateTarget::Field(FieldResolution::Unknown { model, segment }) => {
                        Some(FieldFailure::Unknown { model, segment })
                    }
                    UpdateTarget::Field(
                        FieldResolution::Resolved { .. }
                        | FieldResolution::UnsupportedLookup { .. }
                        | FieldResolution::JoinNotPermitted { .. },
                    ) => None,
                };
                read
            }
            FieldReading::GetField => {
                let names = lookup_names(db, env, model, value);
                let failure = (names == SegmentNames::Unknown)
                    .then(|| FieldFailure::unknown(db, model, value));
                FieldPath::single(model, names, 0..value.len(), failure)
            }
            FieldReading::CreateKeyword => {
                let failure = match resolve_create_kwarg(db, env, model, value) {
                    FieldResolution::Unknown { model, segment } => {
                        Some(FieldFailure::Unknown { model, segment })
                    }
                    FieldResolution::Resolved { .. }
                    | FieldResolution::UnsupportedLookup { .. }
                    | FieldResolution::JoinNotPermitted { .. } => None,
                };
                FieldPath::single(
                    model,
                    lookup_names(db, env, model, value),
                    0..value.len(),
                    failure,
                )
            }
            FieldReading::ModelParam => {
                let mut names = lookup_names(db, env, model, value);
                let mut failure = None;
                if names == SegmentNames::Unknown {
                    if property_constructor_parameters(db, env, model)
                        .iter()
                        .any(|(name, _)| name == value)
                    {
                        names = SegmentNames::Attribute(Name::new(value));
                    } else {
                        failure = Some(FieldFailure::unknown(db, model, value));
                    }
                }
                FieldPath::single(model, names, 0..value.len(), failure)
            }
            FieldReading::DateField { datetime } => {
                let mut read = lookup_path(db, env, model, value, 0, end);
                if read.failure.is_none() {
                    read.failure = date_field_failure(db, env, &read, value, datetime);
                }
                read
            }
            FieldReading::FilterPath { declared } => {
                let mut read = filter_path(db, env, model, value);
                // django-filter lets a list name a filter the filterset declares in place of a
                // field
                if let Some(filterset) = declared
                    && filterset_declares(db, env, filterset, value) != Some(false)
                {
                    read.failure = None;
                    if let [(_, segment)] = read.segments.as_mut_slice()
                        && filterset_declares(db, env, filterset, value) == Some(true)
                    {
                        segment.names = SegmentNames::Declared {
                            class: filterset,
                            name: Name::new(value),
                        };
                    }
                }
                read
            }
        }
    }

    /// what the code reading the string refuses about it, against the first of its models it
    /// refuses it for. `None` where it accepts it, or where refusing it is no error
    pub(in crate::types) fn failure(
        &self,
        db: &'db dyn Db,
        env: &ProgramEnvironment<'db>,
    ) -> Option<(StaticClassLiteral<'db>, FieldFailure)> {
        if !self.checked {
            return None;
        }
        self.models
            .iter()
            .find_map(|model| Some((*model, self.read(db, env, *model).failure?)))
    }

    /// what a diagnostic says of `failure`, the failure of the string against `model`
    pub(in crate::types) fn failure_message(
        &self,
        db: &'db dyn Db,
        model: StaticClassLiteral<'db>,
        failure: &FieldFailure,
    ) -> String {
        let owner = &self.owner;
        match failure {
            FieldFailure::Unknown {
                model: named,
                segment,
            } => match self.site {
                FieldSite::QuerysetFieldNames => {
                    format!("Model `{named}` has no field `{segment}`")
                }
                FieldSite::QuerysetLookup | FieldSite::Expression | FieldSite::OuterReference
                    if **segment == *self.path() =>
                {
                    format!("Model `{named}` has no field `{segment}`")
                }
                FieldSite::QuerysetLookup | FieldSite::Expression | FieldSite::OuterReference => {
                    format!(
                        "Model `{named}` has no field `{segment}` (in lookup `{}`)",
                        self.path()
                    )
                }
                FieldSite::QuerysetSelectRelated => format!(
                    "Model `{named}` has no field `{segment}` ({})",
                    self.within_path()
                ),
                _ => format!("Model `{named}` has no field `{segment}` (in `{owner}`)"),
            },
            FieldFailure::UnsupportedLookup { lookups, field } => format!(
                "Unsupported lookup `{lookups}` for `{field}` or join on the field not permitted \
                 (in lookup `{}`)",
                self.path()
            ),
            FieldFailure::JoinNotPermitted { segment, field } => format!(
                "Cannot resolve keyword `{segment}` into field. Join on `{field}` not permitted \
                 ({})",
                self.within_path()
            ),
            FieldFailure::NotFollowable { model, segment } => format!(
                "`{segment}` of model `{model}` is not a foreign key or a one-to-one field ({})",
                self.within_path()
            ),
            FieldFailure::NoAttribute { model, segment } => {
                format!("Model `{model}` has no attribute `{segment}` (in `{owner}`)")
            }
            FieldFailure::NotConcrete { model, segment } => {
                let refusal = if self.site == FieldSite::QuerysetConflictUnique {
                    "can't name"
                } else {
                    "can't set"
                };
                format!(
                    "`{segment}` of model `{model}` is not a concrete field, which `{owner}` \
                     {refusal}"
                )
            }
            FieldFailure::NotRelation { model, name, next } => format!(
                "`{name}` of model `{model}` is not a relation, which `{owner}` can't follow to \
                 `{next}`"
            ),
            FieldFailure::NotDate { model, name, kind } => {
                format!(
                    "`{name}` of model `{model}` is not a {kind} field, which `{owner}` truncates"
                )
            }
            FieldFailure::NotEditable { model, name } => format!(
                "`{name}` of model `{model}` is not an editable field, which a model form can't \
                 name (in `{owner}`)"
            ),
            FieldFailure::NotAttribute { model, name } => format!(
                "`{name}` is a lookup on model `{model}`, but not an attribute of its instances \
                 (in `{owner}`)"
            ),
            FieldFailure::ManyToMany { model, name } => {
                format!("`{owner}` can't name the many-to-many field `{name}` of model `{model}`")
            }
            FieldFailure::Joined { model, path } => {
                format!("`{owner}` can't refer to the joined field `{path}` of model `{model}`")
            }
            FieldFailure::Admin(AdminMiss::Field { model, segment }) => {
                format!("Model `{model}` has no field `{segment}` (in `{owner}`)")
            }
            FieldFailure::Admin(AdminMiss::NotFollowable { model, segment }) => format!(
                "`{segment}` of model `{model}` is not a foreign key or a one-to-one field \
                 (in `{owner}`)"
            ),
            FieldFailure::Admin(AdminMiss::NotDisplayed) => {
                let admin = match self.reading {
                    FieldReading::Admin { admin, .. } => admin.name(db).to_string(),
                    _ => String::new(),
                };
                format!(
                    "`{}` is not an entry of `list_display` of admin `{admin}` (in `{owner}`)",
                    self.value
                )
            }
            FieldFailure::Admin(AdminMiss::OwnThrough { model, name }) => format!(
                "`{owner}` can't name the many-to-many field `{name}` of model `{model}`, which \
                 has a through model of its own"
            ),
            FieldFailure::Admin(AdminMiss::Attribute) => {
                let admin = match self.reading {
                    FieldReading::Admin { admin, .. } => admin.name(db).to_string(),
                    _ => String::new(),
                };
                format!(
                    "`{}` is not a field of model `{}`, nor an attribute of it or of admin \
                     `{admin}` (in `{owner}`)",
                    self.value,
                    model.name(db)
                )
            }
        }
    }
}

impl FieldString<'_> {
    /// how the code reading the string reads the names after the field its path reaches
    fn path_end(&self) -> PathEnd {
        match (self.reading, self.site) {
            (FieldReading::Lookup, FieldSite::QuerysetLookup) => PathEnd::Lookup,
            (
                FieldReading::Lookup | FieldReading::ExpressionOrdering,
                FieldSite::Expression | FieldSite::OuterReference,
            )
            | (FieldReading::Ordering | FieldReading::FieldName, FieldSite::QuerysetFieldNames) => {
                PathEnd::Transform
            }
            _ => PathEnd::Unchecked,
        }
    }

    /// `value`, the start of the string's value, with the prefix its reading strips before the path
    /// left out: an ordering's `-`
    fn unprefixed<'v>(&self, value: &'v str) -> &'v str {
        match self.reading {
            FieldReading::Ordering
            | FieldReading::ExpressionOrdering
            | FieldReading::ExpressionReference { ordered: true, .. } => {
                value.strip_prefix('-').unwrap_or(value)
            }
            _ => value,
        }
    }

    /// the path the string's reading reads, with the prefix of an expression's ordering left out
    fn path(&self) -> &str {
        match self.reading {
            FieldReading::ExpressionOrdering
            | FieldReading::ExpressionReference { ordered: true, .. } => {
                self.value.strip_prefix('-').unwrap_or(&self.value)
            }
            _ => &self.value,
        }
    }

    /// where a diagnostic says the string is: a path is named beside the method it is given to
    fn within_path(&self) -> String {
        if self.value.contains("__") {
            format!("in `{}` path `{}`", self.owner, self.value)
        } else {
            format!("in `{}`", self.owner)
        }
    }
}

impl FieldFailure {
    fn unknown(db: &dyn Db, model: StaticClassLiteral<'_>, segment: &str) -> Self {
        Self::Unknown {
            model: model.name(db).as_str().into(),
            segment: segment.into(),
        }
    }
}

impl<'db> FieldPath<'db> {
    fn nothing() -> Self {
        Self {
            segments: Vec::new(),
            failure: None,
        }
    }

    fn single(
        model: StaticClassLiteral<'db>,
        names: SegmentNames<'db>,
        span: Range<usize>,
        failure: Option<FieldFailure>,
    ) -> Self {
        Self {
            segments: vec![(
                span,
                WalkedSegment {
                    index: 0,
                    model,
                    names,
                },
            )],
            failure,
        }
    }

    /// the segment whose range within the value holds `offset`, a position within the value
    pub(in crate::types) fn segment_at(
        &self,
        offset: usize,
    ) -> Option<&(Range<usize>, WalkedSegment<'db>)> {
        self.segments
            .iter()
            .find(|(span, _)| span.start <= offset && offset <= span.end)
    }
}

/// the ranges within `path` of its `__`-separated segments, after `prefix` bytes the reading
/// strips
fn segment_spans(path: &str, prefix: usize) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut start = prefix;
    for segment in path.split("__") {
        spans.push(start..start + segment.len());
        start += segment.len() + 2;
    }
    spans
}

/// the lookup `path`, `prefix` bytes into the value, read against `model`
fn lookup_path<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    path: &str,
    prefix: usize,
    end: PathEnd,
) -> FieldPath<'db> {
    let walk = walk_lookup(db, env, model, path, end);
    let spans = segment_spans(path, prefix);
    let failure = match walk.resolution {
        FieldResolution::Unknown { model, segment } => {
            Some(FieldFailure::Unknown { model, segment })
        }
        FieldResolution::UnsupportedLookup { lookups, field } => {
            Some(FieldFailure::UnsupportedLookup { lookups, field })
        }
        FieldResolution::JoinNotPermitted { segment, field } => {
            Some(FieldFailure::JoinNotPermitted { segment, field })
        }
        FieldResolution::Resolved { .. } => None,
    };
    FieldPath {
        segments: walk
            .segments
            .into_iter()
            .filter_map(|segment| Some((spans.get(segment.index)?.clone(), segment)))
            .collect(),
        failure,
    }
}

/// why `BaseConstraint._check_references` refuses `path`, which goes on past `name`, a field of
/// `model`, to `rest`: `name` is a relation, and the first segment of `rest` no lookup of it, so
/// that the path joins the model the relation points at (`models.E041`)
fn joined_failure<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
    rest: &str,
    path: &str,
) -> Option<FieldFailure> {
    let field = field_ref(db, env, model, name)?;
    let next = rest.split("__").next()?;
    let class = field_class_key(db, env, &field)?;
    let answers = field_answers(db, env.resolver_environment(db), class, next);
    (field.is_relation && answers == Some(false)).then(|| FieldFailure::Joined {
        model: model.name(db).as_str().into(),
        path: path.into(),
    })
}

/// why `dates()` or `datetimes()` refuses the field `path` reaches, `read` against a model:
/// `TruncBase` refuses a field that is no `DateField` or `TimeField` with a `TypeError`, and one it
/// can't truncate to its output, a `DateField` for `dates()` and a `DateTimeField` for
/// `datetimes()`, with a `ValueError`. a path ending in a transform, or at a name whose field class
/// can't be read, is left alone
fn date_field_failure<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    read: &FieldPath<'db>,
    path: &str,
    datetime: bool,
) -> Option<FieldFailure> {
    let (_, last) = read.segments.last()?;
    if last.index + 1 != path.split("__").count() {
        return None;
    }
    let (SegmentNames::Field(name) | SegmentNames::Attname(name)) = &last.names else {
        return None;
    };
    let field = field_ref(db, env, last.model, name)?;
    let class = instance_static_class(db, env, field.declared_type?)?;
    let derives = |class_name| has_base_named(db, class, "django.db.models.fields", class_name);
    let (kind, refused) = if datetime {
        ("datetime", !derives("DateTimeField"))
    } else {
        ("date", !derives("DateField"))
    };
    refused.then(|| FieldFailure::NotDate {
        model: last.model.name(db).as_str().into(),
        name: path.rsplit("__").next().unwrap_or(path).into(),
        kind,
    })
}

/// why `only()` or `defer()` refuses the path `read` reached, `read` against a model: the select
/// mask they build raises a `FieldError` for a name after a field that is no relation, a
/// registered transform as `published__year` included
fn loaded_field_failure<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    read: &FieldPath<'db>,
    path: &str,
) -> Option<FieldFailure> {
    read.segments.windows(2).find_map(|pair| {
        let [(_, field), (span, next)] = pair else {
            return None;
        };
        let (SegmentNames::Field(name) | SegmentNames::Attname(name)) = &field.names else {
            return None;
        };
        if next.names != SegmentNames::Lookup || field_ref(db, env, field.model, name)?.is_relation
        {
            return None;
        }
        Some(FieldFailure::NotRelation {
            model: field.model.name(db).as_str().into(),
            name: name.as_str().into(),
            next: path.get(span.clone())?.into(),
        })
    })
}

/// what the single name `name` names on `model`, read as the first segment of a lookup
fn lookup_names<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> SegmentNames<'db> {
    LookupField::resolve_segment_named(db, env, model, name).1
}

/// what `name` names where it is a member django adds to `model` spelled from a field's name,
/// `get_color_display`: the member django adds, never a method of the model's own of that name
fn spelled_member<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<SegmentNames<'db>> {
    let (_, field) = field_spelled_member_declaration(db, env, model, name)?;
    Some(SegmentNames::Spelled {
        field: Name::new(name.get(field.clone())?),
        prefix: name.get(..field.start)?.into(),
        suffix: name.get(field.end..)?.into(),
    })
}

/// whether an instance of `model` has the attribute `name`
fn has_attribute<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> bool {
    !matches!(
        Type::instance(db, env, model.default_specialization(db))
            .member(db, env, name)
            .place,
        Place::Undefined
    )
}

/// what `name`, a field of the form `modelform_factory` makes of `model`, names, and whether the
/// form refuses it
///
/// `fields_for_model` makes a form field of each of the model's forward fields the list names,
/// by its name: `pk`, an attname and a reverse relation are names of no such field, and
/// `ModelFormMetaclass` raises a `FieldError` for each
fn form_field<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> (SegmentNames<'db>, bool) {
    if name == "pk" {
        return (lookup_names(db, env, model, name), true);
    }
    match field_ref(db, env, model, name) {
        Some(field) if field.attname_of.is_none() => (SegmentNames::Field(Name::new(name)), false),
        Some(_) => (lookup_names(db, env, model, name), true),
        None => (lookup_names(db, env, model, name), true),
    }
}

/// why `ModelAdminChecks._check_field_spec_item` refuses `name`, an entry of the `fields` of
/// `admin` it reads (see [`fields_checked_entries`]), as [`admin_field_spec_failure`] says. it
/// reads `fields` only where `fieldsets` is falsy
fn admin_fields_through_failure<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    admin: StaticClassLiteral<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<FieldFailure> {
    if !configured_falsy(db, env, admin, "fieldsets", "django.") {
        return None;
    }
    admin_field_spec_failure(db, env, admin, model, name)
}

/// why `ModelAdminChecks._check_field_spec_item` refuses `name`, an entry it reads of the
/// `fields` of `admin` or of one of its `fieldsets`: a many-to-many field of `model` with a
/// through model of the project's own (`admin.E013`). it leaves out an entry of
/// `readonly_fields`
fn admin_field_spec_failure<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    admin: StaticClassLiteral<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<FieldFailure> {
    match class_strings(db, admin, Name::new_static("readonly_fields")) {
        ClassStrings::Strings(entries) if !entries.iter().any(|entry| **entry == *name) => {}
        // `BaseModelAdmin.readonly_fields` is `()`
        ClassStrings::Djangos(declarer) if declarer.starts_with(ADMIN_OPTIONS) => {}
        _ => return None,
    }
    many_to_many_with_own_through(db, env, model, name).then(|| {
        FieldFailure::Admin(AdminMiss::OwnThrough {
            model: model.name(db).as_str().into(),
            name: name.into(),
        })
    })
}

/// the lists of field names in `value`, what the body of `admin` binds its option `name` to,
/// that make django's admin checks raise `TypeError`: the entries of `fields` where `fieldsets`
/// is falsy, and of `fieldsets`, the checks read (see [`fields_checked_entries`] and
/// [`fieldsets_checked_entries`]). `_check_field_spec_item` looks a list up with
/// `Options.get_field`, in a dictionary, unless `readonly_fields` holds it, as a sequence of
/// strings never does
pub(in crate::types) fn admin_unhashable_field_lists<'a>(
    db: &dyn Db,
    env: &ProgramEnvironment<'_>,
    admin: StaticClassLiteral<'_>,
    name: &str,
    value: &'a ast::Expr,
) -> Vec<&'a ast::ExprList> {
    if !matches!(name, "fields" | "fieldsets")
        || !is_checked_model_admin(db, admin)
        || admin_registered_models(db, admin).is_empty()
    {
        return Vec::new();
    }
    match class_strings(db, admin, Name::new_static("readonly_fields")) {
        ClassStrings::Strings(_) => {}
        // `BaseModelAdmin.readonly_fields` is `()`
        ClassStrings::Djangos(declarer) if declarer.starts_with(ADMIN_OPTIONS) => {}
        _ => return Vec::new(),
    }
    let checked = match name {
        "fields" if configured_falsy(db, env, admin, "fieldsets", "django.") => {
            fields_checked_entries(value)
        }
        "fieldsets" => fieldsets_checked_entries(value),
        _ => None,
    };
    checked.map(|checked| checked.lists).unwrap_or_default()
}

/// the module of django's `ModelAdmin`, whose classes give an admin's defaults
const ADMIN_OPTIONS: &str = "django.contrib.admin.options.";

/// why the form `ModelAdmin.get_form` makes for `model` refuses `name`, an entry of `option` of
/// `admin`, `fields` or `fieldsets`: it hands the names `get_fieldsets` gives to
/// `modelform_factory` less those `readonly_fields` and `exclude` give, and the form raises a
/// `FieldError` for a name that is neither a field of the model nor one the admin's `form`
/// declares, and for a field that isn't editable. read only where the admin's methods making the
/// form are django's. `get_fieldsets` gives `fieldsets` where it is truthy, and `fields` where it
/// isn't
fn admin_form_field_failure<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    option: AdminOption,
    admin: StaticClassLiteral<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<FieldFailure> {
    let methods = [
        "get_form",
        "get_fieldsets",
        "get_readonly_fields",
        "get_exclude",
    ];
    if methods
        .iter()
        .any(|method| !member_definer_is_djangos(db, admin, method))
    {
        return None;
    }
    if option == AdminOption::Fields
        && (!member_definer_is_djangos(db, admin, "get_fields")
            || !configured_falsy(db, env, admin, "fieldsets", "django."))
    {
        return None;
    }
    // `BaseModelAdmin` gives no `readonly_fields` and no `exclude`
    let leaves_out = |option| match class_strings(db, admin, Name::new_static(option)) {
        ClassStrings::Strings(entries) => entries.iter().any(|entry| **entry == *name),
        ClassStrings::None | ClassStrings::Unbound => false,
        ClassStrings::Djangos(declarer) => !declarer.starts_with(ADMIN_OPTIONS),
        ClassStrings::Unreadable => true,
    };
    if leaves_out("readonly_fields") || leaves_out("exclude") {
        return None;
    }
    // `BaseModelAdmin.form` is `forms.ModelForm`, which declares no field and leaves none out
    let form = match configured(db, env, admin, "form", "django.") {
        Ok(None) => None,
        Ok(Some(form)) => Some(form.as_class_literal()?.as_static()?),
        Err(Unreadable) => return None,
    };
    // `get_form` leaves out the names the form's `Meta.exclude` gives too
    if let Some(form) = form {
        match configured(db, env, form, "Meta", "django.") {
            Ok(None) => {}
            Ok(Some(meta)) => {
                if class_binds(db, meta.as_class_literal()?.as_static()?, "exclude") {
                    return None;
                }
            }
            Err(Unreadable) => return None,
        }
    }
    if field_is_editable(db, model, name) == Some(false) {
        return Some(FieldFailure::NotEditable {
            model: model.name(db).as_str().into(),
            name: name.into(),
        });
    }
    let (_, refused) = form_field(db, env, model, name);
    if !refused {
        return None;
    }
    if let Some(form) = form
        && form_declares(db, env, form, name) != Some(false)
    {
        return None;
    }
    Some(FieldFailure::unknown(db, model, name))
}

/// `path` read as django-filter's `get_field_parts` reads it against `model`: each segment a name
/// `Options.get_field` knows on the model the path has reached, which a relation moves on to the
/// model it points at and a field of another kind leaves where it is
fn filter_path<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    path: &str,
) -> FieldPath<'db> {
    let mut model = model;
    let mut segments = Vec::new();
    for (index, (segment, span)) in path.split("__").zip(segment_spans(path, 0)).enumerate() {
        let found = LookupField::resolve(db, env, model, segment);
        let names = SegmentNames::of_lookup_field(&found, Name::new(segment));
        segments.push((
            span,
            WalkedSegment {
                index,
                model,
                names,
            },
        ));
        match found {
            LookupField::Field(field) if field.is_relation => match field.relation_model {
                Some(target) => model = target,
                // a relation to a model that can't be told ends what can be read
                None => break,
            },
            LookupField::Field(_) => {}
            LookupField::Reverse { source, .. } => model = source,
            LookupField::Undetermined => break,
            LookupField::Unknown => {
                return FieldPath {
                    segments,
                    failure: Some(FieldFailure::unknown(db, model, segment)),
                };
            }
        }
    }
    FieldPath {
        segments,
        failure: None,
    }
}

// ---------------------------------------------------------------------------
// the strings each site gives
// ---------------------------------------------------------------------------

/// the literal string entries of a class-body field list, exhaustively. `None` when the value is
/// not a list this can read whole — a comprehension, a name, a concatenation, or a list holding
/// any non-literal element — because a list read in part can't tell a typo from an entry given
/// elsewhere
fn literal_field_list(value: &ast::Expr) -> Option<Vec<&ast::ExprStringLiteral>> {
    let elements = match value {
        // `fields = "__all__"` and drf's `ordering_fields = "__all__"`: a bare string is a
        // sentinel, never a field name
        ast::Expr::StringLiteral(_) => return Some(Vec::new()),
        ast::Expr::List(list) => &list.elts,
        ast::Expr::Tuple(tuple) => &tuple.elts,
        // `filterset_fields = {"title": ["exact"]}` maps a field path to the lookups allowed on
        // it — the keys are the field paths
        ast::Expr::Dict(dict) => {
            return dict
                .items
                .iter()
                .map(|item| item.key.as_ref()?.as_string_literal_expr())
                .collect();
        }
        _ => return None,
    };
    elements
        .iter()
        .map(ast::Expr::as_string_literal_expr)
        .collect()
}

/// where the text of `literal`'s value starts in the source, where every character of it is
/// written as itself
fn text_start(literal: &ast::ExprStringLiteral) -> Option<TextSize> {
    let [part] = literal.value.as_slice() else {
        return None;
    };
    let content = part.content_range();
    // an escape always writes a character in more than one
    (content.len() == TextSize::try_from(part.value.len()).ok()?).then_some(content.start())
}

/// the builder of the field strings of one site
struct Strings<'a, 'db> {
    site: FieldSite,
    owner: &'a str,
    models: SmallVec<[StaticClassLiteral<'db>; 1]>,
    reading: FieldReading<'db>,
    checked: bool,
    only: Option<TextRange>,
}

impl<'db> Strings<'_, 'db> {
    fn of(self, literals: &[&ast::ExprStringLiteral]) -> Vec<FieldString<'db>> {
        literals
            .iter()
            .filter(|literal| is_wanted(self.only, literal))
            .map(|literal| FieldString {
                site: self.site,
                owner: Name::new(self.owner),
                literal: literal.range(),
                value: literal.value.to_str().into(),
                text_start: text_start(literal),
                models: self.models.clone(),
                reading: self.reading,
                checked: self.checked,
            })
            .collect()
    }
}

/// whether `literal` is one of the strings asked for: `only` the literal at that range, or all
fn is_wanted(only: Option<TextRange>, literal: &ast::ExprStringLiteral) -> bool {
    only.is_none_or(|only| only == literal.range())
}

/// the field strings of `class`'s body binding `name` to `value`, or `only` the one whose literal,
/// or keyword name, is at that range. `enclosing` is the class whose body `class` is declared in,
/// which a nested `Meta` is read for, and `expression_type` answers the type of an expression of
/// `value`
#[expect(clippy::too_many_arguments)]
pub(in crate::types) fn class_attribute_field_strings<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    enclosing: Option<StaticClassLiteral<'db>>,
    name: &'a str,
    value: &'a ast::Expr,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    only: Option<TextRange>,
) -> Vec<FieldString<'db>> {
    let call_class =
        |call: &ast::ExprCall| expression_type(&call.func)?.as_class_literal()?.as_static();
    let strings = |site, models: SmallVec<_>, reading, checked| Strings {
        site,
        owner: name,
        models,
        reading,
        checked,
        only,
    };
    let one = |model| SmallVec::from_elem(model, 1);

    if let Some(option) = AdminOption::from_name(name)
        && is_checked_model_admin(db, class)
    {
        let models: SmallVec<_> = admin_registered_models(db, class).into_iter().collect();
        if models.is_empty() {
            return Vec::new();
        }
        let reading = |entrywise, form| FieldReading::Admin {
            option,
            admin: class,
            entrywise,
            form,
        };
        return match option {
            AdminOption::Fieldsets => {
                // an entry the checks raise `TypeError` for ends every check
                let checked = fieldsets_checked_entries(value)
                    .filter(|checked| checked.lists.is_empty())
                    .map(|checked| checked.names)
                    .unwrap_or_default();
                let form = fieldsets_form_entries(value).is_some();
                option
                    .entries(value)
                    .into_iter()
                    .flat_map(|literal| {
                        let entrywise = checked
                            .iter()
                            .any(|checked| checked.range() == literal.range());
                        strings(
                            FieldSite::Admin(option),
                            models.clone(),
                            reading(entrywise, form),
                            true,
                        )
                        .of(&[literal])
                    })
                    .collect()
            }
            _ => strings(
                FieldSite::Admin(option),
                models,
                reading(
                    option == AdminOption::Fields
                        && fields_checked_entries(value)
                            .is_some_and(|checked| checked.lists.is_empty()),
                    option == AdminOption::Fields,
                ),
                true,
            )
            .of(&option.entries(value)),
        };
    }

    // `fields` / `exclude` / `ordering` all sit in a nested `Meta`; the view attributes sit in
    // the view's own body
    let meta = (class.name(db) == "Meta").then_some(class);
    let declaring = meta.and(enclosing);

    // django checks a model's options on each model it registers that reads them: the model
    // declaring them, or for an abstract one each model whose options come from its `Meta`. the
    // options of an abstract model no model reads are read against it unchecked, and those of a
    // model that may be abstract are left alone
    let option_models = || -> Option<(SmallVec<_>, bool)> {
        let (meta, model) = (meta?, declaring.filter(|model| is_model(db, *model))?);
        if is_registered_model(db, env, model) == Some(true) {
            return Some((one(model), true));
        }
        let readers = abstract_meta_readers(db, env, model, meta, name)?;
        Some(if readers.is_empty() {
            (one(model), false)
        } else {
            (readers.into_iter().collect(), true)
        })
    };

    if let Some(option) = LocalFieldsOption::from_name(name)
        && let Some((models, checked)) = option_models()
    {
        let mut found = strings(
            FieldSite::ModelLocalFields(option),
            models.clone(),
            FieldReading::LocalField {
                descending: option == LocalFieldsOption::Indexes,
            },
            checked,
        )
        .of(&option.entries(db, value, call_class));
        let option = match option {
            LocalFieldsOption::Indexes => ExpressionOption::Indexes,
            LocalFieldsOption::Constraints => ExpressionOption::Constraints,
            LocalFieldsOption::UniqueTogether => return found,
        };
        for reference in expression_references(db, env, option, value, expression_type) {
            let (literal, value, text_start, ordered) = match reference {
                Reference::String(source) => {
                    if !is_wanted(only, source.literal) {
                        continue;
                    }
                    let literal = source.literal;
                    let text_start = text_start(literal);
                    (
                        literal.range(),
                        literal.value.to_str(),
                        text_start,
                        source.ordered,
                    )
                }
                Reference::Keyword(keyword) => {
                    if only.is_some_and(|only| only != keyword.range()) {
                        continue;
                    }
                    let start = Some(keyword.start());
                    (keyword.range(), keyword.as_str(), start, false)
                }
            };
            found.push(FieldString {
                site: FieldSite::ModelExpressionReference(option),
                owner: Name::new(name),
                literal,
                value: value.into(),
                text_start,
                models: models.clone(),
                reading: FieldReading::ExpressionReference { option, ordered },
                checked,
            });
        }
        return found;
    }

    if name == "ordering" {
        let Some((models, checked)) = option_models() else {
            return Vec::new();
        };
        let Some(literals) = literal_field_list(value) else {
            return Vec::new();
        };
        return strings(
            FieldSite::ModelOrdering,
            models,
            FieldReading::Ordering,
            checked,
        )
        .of(&literals);
    }

    if let (Some(meta), Some(declaring)) = (meta, declaring)
        && matches!(name, "fields" | "exclude")
    {
        if let Some(declarer) = meta_fields_declarer(db, declaring) {
            // a serializer's / form's `Meta.fields`: the model is `Meta.model`
            let Some(model) = meta_model(db, meta) else {
                return Vec::new();
            };
            let Some(literals) = literal_field_list(value) else {
                return Vec::new();
            };
            let (site, reading, checked) = match (declarer, name) {
                (MetaFieldsDeclarer::ModelSerializer, "fields") => (
                    FieldSite::SerializerFields,
                    FieldReading::MetaFields { declaring },
                    true,
                ),
                (MetaFieldsDeclarer::ModelSerializer, _) => (
                    FieldSite::SerializerExclude,
                    FieldReading::MetaFields { declaring },
                    true,
                ),
                // `fields_for_model` drops a name `exclude` lists too before anything reads it
                (MetaFieldsDeclarer::ModelForm, "fields") => (
                    FieldSite::ModelFormFields,
                    FieldReading::FormField {
                        declared: Some(declaring),
                    },
                    !class_binds(db, meta, "exclude"),
                ),
                // django drops an unknown `exclude` entry without complaint
                (MetaFieldsDeclarer::ModelForm, _) => (
                    FieldSite::ModelFormExclude,
                    FieldReading::FormField {
                        declared: Some(declaring),
                    },
                    false,
                ),
            };
            return strings(site, one(model), reading, checked).of(&literals);
        }
        if is_django_filter_filterset(db, declaring) {
            let Some(model) = meta_model(db, meta) else {
                return Vec::new();
            };
            let Some(literals) = literal_field_list(value) else {
                return Vec::new();
            };
            let (site, checked) = if name == "fields" {
                (FieldSite::FilterSetFields, true)
            } else {
                // `get_fields` drops the names `exclude` lists from those `fields` does, and a
                // name naming nothing drops nothing
                (FieldSite::FilterSetExclude, false)
            };
            // `get_filters` lets a list or a tuple name a declared filter in place of a field
            let declared =
                matches!(value, ast::Expr::List(_) | ast::Expr::Tuple(_)).then_some(declaring);
            return strings(
                site,
                one(model),
                FieldReading::FilterPath { declared },
                checked,
            )
            .of(&literals);
        }
        return Vec::new();
    }

    // a drf view's filter backends read these off the view
    if let Some((site, reading)) = match name {
        "ordering_fields" => Some((FieldSite::DrfOrderingFields, FieldReading::Lookup)),
        "filterset_fields" => Some((FieldSite::DrfFiltersetFields, FieldReading::Lookup)),
        "search_fields" => Some((FieldSite::DrfSearchFields, FieldReading::Search)),
        _ => None,
    } && let Some(model) = drf_view_model(db, class)
    {
        let Some(literals) = literal_field_list(value) else {
            return Vec::new();
        };
        return strings(site, one(model), reading, true).of(&literals);
    }

    if has_base_named(db, class, NEAPOLITAN_MODULE, "CRUDView") {
        return crud_view_strings(db, env, class, name, value)
            .map(|(site, model, reading, literals)| {
                strings(site, one(model), reading, true).of(&literals)
            })
            .unwrap_or_default();
    }

    if name == "fields"
        && has_base_named(db, class, "django.views.generic.edit", "ModelFormMixin")
        && let Some(model) = edit_view_form_model(db, env, class)
        && let Some(literals) = literal_field_list(value)
    {
        return strings(
            FieldSite::EditViewFields,
            one(model),
            FieldReading::FormField { declared: None },
            true,
        )
        .of(&literals);
    }

    Vec::new()
}

/// a model option whose indexes or constraints refer to fields in their expressions
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::types) enum ExpressionOption {
    /// `Meta.indexes`
    Indexes,
    /// `Meta.constraints`
    Constraints,
}

/// a name an index's or a constraint's expression refers to: a string read as an `F()`, or the
/// name of a keyword of a `Q`
enum Reference<'a> {
    String(SourceString<'a>),
    Keyword(&'a ast::Identifier),
}

/// the names `Model._get_expr_references` reads off the indexes or the constraints `value` lists,
/// for the checks django runs on each: the `F()`s and the strings read as `F()`s of the
/// expressions an `Index` or a `UniqueConstraint` is given in place of `fields`, a string among
/// them an `F()` too, and the lookups and the `F()`s of the `Q` a `CheckConstraint` or a
/// `UniqueConstraint` is given as its `condition`. a class overriding django's `__init__` or
/// `check` may read them in any way, and is left alone
fn expression_references<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    option: ExpressionOption,
    value: &'a ast::Expr,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
) -> Vec<Reference<'a>> {
    const CONSTRAINTS_MODULE: &str = "django.db.models.constraints";
    let Some(elements) = list_or_tuple_elements(value) else {
        return Vec::new();
    };
    let references = |expr: &'a ast::Expr, found: &mut Vec<Reference<'a>>| {
        let mut expressions = Expressions {
            db,
            env,
            expression_type,
            found: Vec::new(),
            outer: Vec::new(),
        };
        expressions.visit_expr(expr);
        found.extend(expressions.found.into_iter().map(Reference::String));
        let mut keywords = Vec::new();
        collect_q_lookup_keywords(db, env, expr, expression_type, &mut keywords);
        found.extend(
            keywords
                .into_iter()
                .filter_map(|keyword| keyword.arg.as_ref())
                .map(Reference::Keyword),
        );
    };
    let mut found = Vec::new();
    for call in elements.iter().filter_map(ast::Expr::as_call_expr) {
        let Some(class) = expression_type(&call.func)
            .and_then(Type::as_class_literal)
            .and_then(ClassLiteral::as_static)
        else {
            continue;
        };
        let reads = |module, name| {
            has_base_named(db, class, module, name)
                && member_definer_is_djangos(db, class, "__init__")
                && member_definer_is_djangos(db, class, "check")
        };
        let (expressions, condition) = match option {
            ExpressionOption::Indexes => (reads("django.db.models.indexes", "Index"), false),
            ExpressionOption::Constraints if reads(CONSTRAINTS_MODULE, "UniqueConstraint") => {
                (true, true)
            }
            ExpressionOption::Constraints => (false, reads(CONSTRAINTS_MODULE, "CheckConstraint")),
        };
        if expressions {
            for argument in &call.arguments.args {
                match argument {
                    ast::Expr::StringLiteral(literal) => {
                        found.push(Reference::String(SourceString {
                            literal,
                            ordered: false,
                        }));
                    }
                    argument => references(argument, &mut found),
                }
            }
        }
        // the checks read a condition only where it is a `Q`
        if condition
            && let Some(keyword) = call.arguments.find_keyword("condition")
            && is_q_instance(db, env, expression_type(&keyword.value))
        {
            references(&keyword.value, &mut found);
        }
    }
    found
}

/// the module neapolitan declares its views in
const NEAPOLITAN_MODULE: &str = "neapolitan.views";

/// whether `class` is a django-filter `FilterSet` whose metaclass makes its filters, and makes
/// them from its `Meta` as django-filter's own `get_filters` and `get_fields` do
fn is_django_filter_filterset(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    const FILTERSET_MODULE: &str = "django_filters.filterset";
    has_base_named(db, class, FILTERSET_MODULE, "BaseFilterSet")
        && metaclass_has_base_named(db, class, FILTERSET_MODULE, "FilterSetMetaclass")
        && ["get_filters", "get_fields", "filter_for_field"]
            .iter()
            .all(|method| {
                member_definer_module(db, class, method).as_deref() == Some(FILTERSET_MODULE)
            })
}

/// the value `getattr(class, name)` gives, read through `class`'s mro up to the first class of
/// the library whose code reads it, which declares the default: one whose module starts with
/// `library`, or one of django's. `None` where nothing before that binds `name`
fn configured<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
    library: &str,
) -> Result<Option<Type<'db>>, Unreadable> {
    Ok(configured_binding(db, env, class, name, library)?.map(|(_, bound)| bound))
}

/// what [`configured`] reads, with the class along the mro whose body binds it
fn configured_binding<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
    library: &str,
) -> Result<Option<(StaticClassLiteral<'db>, Type<'db>)>, Unreadable> {
    for ancestor in class.iter_mro(db, None) {
        let ancestor = match ancestor {
            ClassBase::Class(ancestor) => ancestor,
            // `typing.Generic` and `Protocol` bind nothing a library reads
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => return Err(Unreadable),
        };
        let Some(literal) = ancestor.class_literal(db).as_static() else {
            return Err(Unreadable);
        };
        let module = file_to_module(db, literal.program_file(db).resolver_file(db));
        let is_library = module.is_some_and(|module| {
            let module = module.name(db).as_str();
            module.starts_with(library) || module.starts_with("django.")
        });
        if is_library || literal.is_known(db, KnownClass::Object) {
            return Ok(None);
        }
        if let Some(bound) = own_binding(db, env, literal, name)? {
            return Ok(Some((literal, bound)));
        }
    }
    Ok(None)
}

/// whether `getattr(class, name)` is certainly unset or `None`, as read by [`configured`]
fn configured_none<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
    library: &str,
) -> bool {
    matches!(configured(db, env, class, name, library), Ok(None))
        || matches!(configured(db, env, class, name, library), Ok(Some(ty)) if ty.is_none(db))
}

/// whether `getattr(class, name)` is certainly falsy, as read by [`configured`]: unset, bound to
/// a value whose type is always falsy, as `None` and `()` are, or bound to an empty list or
/// dictionary display, whose type doesn't say that it is empty
fn configured_falsy<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
    library: &str,
) -> bool {
    match configured_binding(db, env, class, name, library) {
        Ok(None) => true,
        Ok(Some((binder, bound))) => {
            bound.bool(db, env) == Truthiness::AlwaysFalse || binds_empty_display(db, binder, name)
        }
        Err(Unreadable) => false,
    }
}

/// whether the one binding of `name` that `class`'s body makes is an empty list or dictionary
/// display
fn binds_empty_display(db: &dyn Db, class: StaticClassLiteral<'_>, name: &str) -> bool {
    let body_scope = class.body_scope(db);
    let Some(symbol) = place_table(db, body_scope).symbol_id(name) else {
        return false;
    };
    let mut bindings = use_def_map(db, body_scope).end_of_scope_symbol_bindings(symbol);
    let (Some(binding), None) = (bindings.next(), bindings.next()) else {
        return false;
    };
    let DefinitionState::Defined(definition) = binding.binding else {
        return false;
    };
    let module = parsed_module(db, definition.python_file(db)).load(db);
    let value = match definition.kind(db) {
        DefinitionKind::Assignment(assignment) if assignment.unpack().is_none() => {
            Some(assignment.value(&module))
        }
        DefinitionKind::AnnotatedAssignment(assignment) => assignment.value(&module),
        _ => None,
    };
    match value {
        Some(ast::Expr::List(list)) => list.elts.is_empty(),
        Some(ast::Expr::Dict(dict)) => dict.items.is_empty(),
        _ => false,
    }
}

/// the model `getattr(class, "model")` names, as read by [`configured`]
fn configured_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    library: &str,
) -> Option<StaticClassLiteral<'db>> {
    model_class(db, configured(db, env, class, "model", library).ok()??)
}

/// the model `get_queryset` returns a queryset of, where it is the library's own, reading
/// `queryset` where it is set and `model` otherwise
fn configured_queryset_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    library: &str,
) -> Option<StaticClassLiteral<'db>> {
    if !member_defined_in(db, class, "get_queryset", library) {
        return None;
    }
    match configured(db, env, class, "queryset", library).ok()? {
        Some(queryset) if !queryset.is_none(db) => queryset_or_manager_model(db, env, queryset),
        _ => configured_model(db, env, class, library),
    }
}

/// whether the class `class` reads its attribute `name` from is declared in a module starting
/// with `library`
fn member_defined_in(
    db: &dyn Db,
    class: StaticClassLiteral<'_>,
    name: &str,
    library: &str,
) -> bool {
    member_definer_module(db, class, name).is_some_and(|module| module.starts_with(library))
}

/// the model whose form django's `ModelFormMixin.get_form_class` makes from `fields`: none where
/// a form class is given, which `fields` may not be given with, or where `get_form_class` isn't
/// django's. it reads `model`, and where that isn't set, the model of `get_queryset()`
fn edit_view_form_model<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
) -> Option<StaticClassLiteral<'db>> {
    const LIBRARY: &str = "django.";
    if !member_defined_in(db, class, "get_form_class", LIBRARY)
        || !configured_none(db, env, class, "form_class", LIBRARY)
    {
        return None;
    }
    match configured(db, env, class, "model", LIBRARY).ok()? {
        Some(model) if !model.is_none(db) => model_class(db, model),
        _ => configured_queryset_model(db, env, class, LIBRARY),
    }
}

/// the strings a neapolitan `CRUDView`'s attribute `name` gives, with the model neapolitan reads
/// them against and how it reads them
///
/// - `fields` are the fields of the form `get_form_class` makes with `modelform_factory`, where
///   no `form_class` is given
/// - `filterset_fields` are the fields of the filterset `get_filterset` makes with
///   `filterset_factory`, where no `filterset_class` is given
/// - `lookup_field` is the lookup `get_object` filters `get_queryset()` with, and the attribute
///   `get_context_data` reads off the object it finds
fn crud_view_strings<'a, 'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    class: StaticClassLiteral<'db>,
    name: &str,
    value: &'a ast::Expr,
) -> Option<(
    FieldSite,
    StaticClassLiteral<'db>,
    FieldReading<'db>,
    Vec<&'a ast::ExprStringLiteral>,
)> {
    match name {
        "fields" => {
            if !member_defined_in(db, class, "get_form_class", NEAPOLITAN_MODULE)
                || !configured_none(db, env, class, "form_class", NEAPOLITAN_MODULE)
            {
                return None;
            }
            Some((
                FieldSite::CrudFields,
                configured_model(db, env, class, NEAPOLITAN_MODULE)?,
                FieldReading::FormField { declared: None },
                literal_field_list(value)?,
            ))
        }
        "filterset_fields" => {
            if !member_defined_in(db, class, "get_filterset", NEAPOLITAN_MODULE)
                || !configured_none(db, env, class, "filterset_class", NEAPOLITAN_MODULE)
            {
                return None;
            }
            Some((
                FieldSite::CrudFiltersetFields,
                configured_model(db, env, class, NEAPOLITAN_MODULE)?,
                FieldReading::FilterPath { declared: None },
                literal_field_list(value)?,
            ))
        }
        "lookup_field" => {
            if !member_defined_in(db, class, "get_object", NEAPOLITAN_MODULE) {
                return None;
            }
            // `get_context_data` reads the lookup off the object `get_object` found, to reverse
            // its urls
            let reading = if member_defined_in(db, class, "get_context_data", NEAPOLITAN_MODULE) {
                FieldReading::ObjectLookup
            } else {
                FieldReading::Lookup
            };
            Some((
                FieldSite::CrudLookupField,
                configured_queryset_model(db, env, class, NEAPOLITAN_MODULE)?,
                reading,
                vec![value.as_string_literal_expr()?],
            ))
        }
        _ => None,
    }
}

/// the field strings of a call of `bound_method`, where it calls a queryset method of django's:
/// the field names `order_by()` and the like take, the keys of a dict unpacked into the
/// keywords of `filter()` and the like, and the names of the `F()` expressions any of them is
/// given. `expression_type` answers the type of an expression of the call. with `only`, just the
/// string whose literal is at that range
pub(in crate::types) fn queryset_call_field_strings<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_method: BoundMethodType<'db>,
    call: &ast::ExprCall,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    only: Option<TextRange>,
) -> Vec<FieldString<'db>> {
    let Some((method_name, kind)) = django_queryset_method(db, env, bound_method) else {
        return Vec::new();
    };
    let self_instance = bound_method.self_instance(db);
    let models: SmallVec<[StaticClassLiteral<'db>; 1]> =
        queryset_or_manager_lookup_models(db, env, self_instance)
            .into_iter()
            .collect();
    if models.is_empty() {
        return Vec::new();
    }
    // a name the queryset's chain added resolves before the model's fields do
    let names = added_names(db, env, self_instance);
    let read = added_names_read(kind, method_name.as_str());
    let is_added = |path: &str| resolves_added_name(db, env, names, read, &models, path);
    let strings = |site, reading| Strings {
        site,
        owner: method_name.as_str(),
        models: models.clone(),
        reading,
        checked: true,
        only,
    };

    let mut found = Vec::new();
    match kind {
        QuerysetMethodKind::FieldNames => {
            // `order_by()`, `earliest()` and `latest()` hand their names to `add_ordering`
            let orders = matches!(
                method_name.as_str(),
                "order_by" | "earliest" | "latest" | "aearliest" | "alatest"
            );
            let literals: Vec<&ast::ExprStringLiteral> = call
                .arguments
                .args
                .iter()
                .filter_map(ast::Expr::as_string_literal_expr)
                .filter(|literal| is_wanted(only, literal))
                .filter(|literal| {
                    let name = literal.value.to_str();
                    !is_added(if orders {
                        name.strip_prefix('-').unwrap_or(name)
                    } else {
                        name
                    })
                })
                .collect();
            let reading = if orders {
                FieldReading::Ordering
            } else if matches!(method_name.as_str(), "only" | "defer") {
                FieldReading::LoadedField
            } else {
                FieldReading::FieldName
            };
            found.extend(strings(FieldSite::QuerysetFieldNames, reading).of(&literals));
        }
        QuerysetMethodKind::Lookup => {
            // `filter(**{"title": …})`: each key of an unpacked dict display is a keyword
            let literals: Vec<&ast::ExprStringLiteral> = call
                .arguments
                .keywords
                .iter()
                .filter(|keyword| keyword.arg.is_none())
                .filter_map(|keyword| keyword.value.as_dict_expr())
                .flat_map(|dict| &dict.items)
                .filter_map(|item| item.key.as_ref()?.as_string_literal_expr())
                .filter(|literal| is_wanted(only, literal))
                .filter(|literal| {
                    let key = literal.value.to_str();
                    !is_method_own_keyword(method_name.as_str(), key) && !is_added(key)
                })
                .collect();
            found.extend(strings(FieldSite::QuerysetLookup, FieldReading::Lookup).of(&literals));
            // `_extract_model_params` reads the keys of the values a row is created with
            let defaults: &[(&str, usize)] = match method_name.as_str() {
                "get_or_create" | "aget_or_create" => &[("defaults", 0)],
                "update_or_create" | "aupdate_or_create" => {
                    &[("defaults", 0), ("create_defaults", 1)]
                }
                _ => &[],
            };
            for (keyword, position) in defaults {
                let Some(ast::Expr::Dict(dict)) =
                    call.arguments.find_argument_value(keyword, *position)
                else {
                    continue;
                };
                let literals: Vec<&ast::ExprStringLiteral> = dict
                    .items
                    .iter()
                    .filter_map(|item| item.key.as_ref()?.as_string_literal_expr())
                    .collect();
                found.extend(
                    Strings {
                        owner: keyword,
                        ..strings(FieldSite::QuerysetDefaults, FieldReading::ModelParam)
                    }
                    .of(&literals),
                );
            }
        }
        QuerysetMethodKind::SelectRelated => {
            let literals: Vec<&ast::ExprStringLiteral> = call
                .arguments
                .args
                .iter()
                .filter_map(ast::Expr::as_string_literal_expr)
                .filter(|literal| is_wanted(only, literal))
                .filter(|literal| !is_added(literal.value.to_str()))
                .collect();
            found.extend(
                strings(
                    FieldSite::QuerysetSelectRelated,
                    FieldReading::SelectRelated,
                )
                .of(&literals),
            );
        }
        QuerysetMethodKind::BulkUpdate => {
            if let Some(fields) = call.arguments.find_argument_value("fields", 1) {
                let literals: Vec<&ast::ExprStringLiteral> = match fields {
                    ast::Expr::Set(set) => &set.elts[..],
                    _ => list_or_tuple_elements(fields).unwrap_or_default(),
                }
                .iter()
                .filter_map(ast::Expr::as_string_literal_expr)
                .collect();
                found.extend(
                    strings(FieldSite::QuerysetBulkUpdate, FieldReading::ConcreteField)
                        .of(&literals),
                );
            }
        }
        QuerysetMethodKind::BulkCreate => {
            // `bulk_create()` hands back no rows before it reads the names
            let empty = match call.arguments.find_argument_value("objs", 0) {
                Some(ast::Expr::List(list)) => list.elts.is_empty(),
                Some(ast::Expr::Tuple(tuple)) => tuple.elts.is_empty(),
                _ => false,
            };
            let sites = [
                ("update_fields", 4, FieldSite::QuerysetConflictUpdate),
                ("unique_fields", 5, FieldSite::QuerysetConflictUnique),
            ];
            for (keyword, position, site) in sites {
                let Some(fields) = call
                    .arguments
                    .find_argument_value(keyword, position)
                    .filter(|_| !empty)
                else {
                    continue;
                };
                let literals: Vec<&ast::ExprStringLiteral> = list_or_tuple_elements(fields)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(ast::Expr::as_string_literal_expr)
                    // `unique_fields` names the primary key `pk` too, which django replaces with
                    // the key's own name
                    .filter(|literal| {
                        site != FieldSite::QuerysetConflictUnique || literal.value.to_str() != "pk"
                    })
                    .collect();
                found.extend(
                    Strings {
                        owner: keyword,
                        ..strings(site, FieldReading::ConcreteField)
                    }
                    .of(&literals),
                );
            }
        }
        QuerysetMethodKind::InBulk => {
            if let Some(ast::Expr::StringLiteral(literal)) = call
                .arguments
                .find_keyword("field_name")
                .map(|keyword| &keyword.value)
            {
                found.extend(
                    Strings {
                        owner: "field_name",
                        ..strings(FieldSite::QuerysetInBulk, FieldReading::GetField)
                    }
                    .of(&[literal]),
                );
            }
        }
        QuerysetMethodKind::Dates => {
            if let Some(ast::Expr::StringLiteral(literal)) =
                call.arguments.find_argument_value("field_name", 0)
                && !is_added(literal.value.to_str())
            {
                let datetime = method_name.as_str() == "datetimes";
                found.extend(
                    strings(
                        FieldSite::QuerysetDates,
                        FieldReading::DateField { datetime },
                    )
                    .of(&[literal]),
                );
            }
        }
        QuerysetMethodKind::PrefetchRelated => {
            // a queryset may already carry lookups that store attributes on its rows
            // (`Prefetch(..., to_attr=...)`), which a later lookup of that name is skipped for.
            // one `BaseManager.get_queryset` makes carries none
            // a manager `from_queryset()` makes calls the method of the queryset its
            // `get_queryset()` makes, which the method is bound to: the manager is the receiver.
            // so is the manager whose `all()` made the queryset
            let receiver = call
                .func
                .as_attribute_expr()
                .map(|attribute| &*attribute.value);
            let plain = match receiver {
                Some(ast::Expr::Call(all_call))
                    if all_call.arguments.is_empty()
                        && let Some(all) = all_call.func.as_attribute_expr()
                        && all.attr.as_str() == "all"
                        && let Some(manager) = expression_type(&all.value) =>
                {
                    manager_queryset_is_plain(db, env, manager, true)
                }
                _ => manager_queryset_is_plain(
                    db,
                    env,
                    receiver.and_then(expression_type).unwrap_or(self_instance),
                    false,
                ),
            };
            let call_class =
                |call: &ast::ExprCall| expression_type(&call.func)?.as_class_literal()?.as_static();
            // what django records as done by the time it reaches each lookup. a lookup that
            // can't be read may record any name as done, which leaves those after it unchecked
            let mut done: Option<Vec<&str>> = Some(Vec::new());
            let mut checked = Vec::new();
            let mut unchecked = Vec::new();
            for argument in &call.arguments.args {
                let Some(lookup) = prefetch_lookup(db, argument, call_class) else {
                    done = None;
                    continue;
                };
                let through = lookup.through.value.to_str();
                let skipped = match (&mut done, lookup.prefetch_to) {
                    (Some(done), Some(prefetch_to)) => {
                        let skipped = done.contains(&prefetch_to);
                        done.push(prefetch_to);
                        if let Some((first, _)) = through.split_once("__") {
                            done.push(first);
                        }
                        skipped
                    }
                    (done, _) => {
                        *done = None;
                        true
                    }
                };
                if plain && !skipped {
                    checked.push(lookup.through);
                } else {
                    unchecked.push(lookup.through);
                }
            }
            let prefetch = |checked| Strings {
                checked,
                ..strings(
                    FieldSite::QuerysetPrefetchRelated,
                    FieldReading::PrefetchRelated,
                )
            };
            found.extend(prefetch(true).of(&checked));
            found.extend(prefetch(false).of(&unchecked));
        }
        _ => {}
    }

    // an `F()` resolves against the query the method builds, an annotation it or the chain
    // adds before the model's fields
    if matches!(
        kind,
        QuerysetMethodKind::Lookup
            | QuerysetMethodKind::FieldNames
            | QuerysetMethodKind::Update
            | QuerysetMethodKind::Annotate
            | QuerysetMethodKind::Aggregate
    ) {
        // `annotate()`, `alias()`, `aggregate()` and `values()` add their keywords one by one, so
        // an `F()` sees the names of the keywords before its own
        let adds_names = matches!(
            kind,
            QuerysetMethodKind::Annotate | QuerysetMethodKind::Aggregate
        ) || method_name.as_str() == "values";
        let arguments = call
            .arguments
            .args
            .iter()
            .map(|argument| (argument, None))
            .chain(
                call.arguments
                    .keywords
                    .iter()
                    .map(|keyword| (&keyword.value, Some(keyword))),
            );
        let mut own_names: Vec<&str> = Vec::new();
        let mut sources: Vec<(SourceString, FieldSite)> = Vec::new();
        'arguments: for (value, keyword) in arguments {
            // each part of the argument, with the name it adds: `None` where it may add any,
            // which a later `F()` may read
            let parts: Vec<(&ast::Expr, Option<Option<&str>>)> = match keyword {
                None => vec![(value, Some(None))],
                Some(ast::Keyword { arg: Some(arg), .. }) => {
                    vec![(value, Some(Some(arg.as_str())))]
                }
                // the items of an unpacked dict display are added in their order too
                Some(ast::Keyword { arg: None, .. }) => match value.as_dict_expr() {
                    Some(dict) => dict
                        .items
                        .iter()
                        .map(|item| {
                            let key = item
                                .key
                                .as_ref()
                                .and_then(ast::Expr::as_string_literal_expr)
                                .map(|key| Some(key.value.to_str()));
                            (&item.value, key)
                        })
                        .collect(),
                    None => vec![(value, None)],
                },
            };
            for (part, adds) in parts {
                let mut expressions = Expressions {
                    db,
                    env,
                    expression_type,
                    found: Vec::new(),
                    outer: Vec::new(),
                };
                expressions.visit_expr(part);
                let outer = expressions.outer.into_iter().map(|literal| {
                    let source = SourceString {
                        literal,
                        ordered: false,
                    };
                    (source, FieldSite::OuterReference)
                });
                let found = expressions
                    .found
                    .into_iter()
                    .map(|source| (source, FieldSite::Expression));
                sources.extend(found.chain(outer).filter(|(source, _)| {
                    if !is_wanted(only, source.literal) {
                        return false;
                    }
                    let path = source.path();
                    let root = path.split_once("__").map_or(path, |(root, _)| root);
                    !own_names.contains(&root)
                        && !resolves_added_name(
                            db,
                            env,
                            names,
                            super::AddedNamesRead::All,
                            &models,
                            path,
                        )
                }));
                if adds_names {
                    match adds {
                        Some(Some(name)) => own_names.push(name),
                        Some(None) => {}
                        None => break 'arguments,
                    }
                }
            }
        }
        for (source, site) in sources {
            let reading = if source.ordered {
                FieldReading::ExpressionOrdering
            } else {
                FieldReading::Lookup
            };
            found.extend(strings(site, reading).of(&[source.literal]));
        }
    }
    found
}

/// the names of the keywords of a call of `bound_method` that name fields, where it calls a
/// queryset method of django's, read as field strings: `place` in `filter(place="a")`,
/// `update(place="b")`, `create(place="c")` and `filter(Q(place="d"))`. the checker reads each
/// keyword with its value in place of these. `expression_type` answers the type of an expression
/// of the call. with `only`, just the keyword whose name is at that range
pub(in crate::types) fn queryset_call_field_keywords<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_method: BoundMethodType<'db>,
    call: &ast::ExprCall,
    expression_type: &dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    only: Option<TextRange>,
) -> Vec<FieldString<'db>> {
    let Some((method_name, _)) = django_queryset_method(db, env, bound_method) else {
        return Vec::new();
    };
    let self_instance = bound_method.self_instance(db);
    let models: SmallVec<[StaticClassLiteral<'db>; 1]> =
        queryset_or_manager_lookup_models(db, env, self_instance)
            .into_iter()
            .collect();
    if models.is_empty() {
        return Vec::new();
    }
    queryset_call_keywords(
        db,
        env,
        method_name.as_str(),
        &call.arguments,
        expression_type,
        added_names(db, env, self_instance),
        &models,
    )
    .into_iter()
    .filter(|keyword| only.is_none_or(|only| only == keyword.name.range()))
    .map(|keyword| {
        let (site, reading) = match keyword.read {
            KeywordRead::Lookup => (FieldSite::QuerysetLookup, FieldReading::Lookup),
            KeywordRead::Create => (FieldSite::QuerysetCreate, FieldReading::CreateKeyword),
            KeywordRead::Update => (FieldSite::QuerysetUpdate, FieldReading::ConcreteField),
        };
        FieldString {
            site,
            owner: method_name.clone(),
            literal: keyword.name.range(),
            value: keyword.name.as_str().into(),
            text_start: Some(keyword.name.start()),
            models: models.clone(),
            reading,
            checked: true,
        }
    })
    .collect()
}

/// the names the queryset's chain added that `string`, given to a call of `bound_method`, may name,
/// spelled out: those the call resolves before the model's fields where the string names them,
/// which [`queryset_call_field_keywords`] and [`queryset_call_field_strings`] leave out as names of
/// no field
pub(in crate::types) fn added_names_given<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    bound_method: BoundMethodType<'db>,
    string: &FieldString<'db>,
) -> Vec<Name> {
    let read = match string.site {
        // a lookup resolves an expression and a filtered relation the chain added, and so does a
        // `Q`, an `F()` and an `OuterRef()` of the call
        FieldSite::QuerysetLookup | FieldSite::Expression | FieldSite::OuterReference => {
            AddedNamesRead::All
        }
        FieldSite::QuerysetFieldNames
        | FieldSite::QuerysetSelectRelated
        | FieldSite::QuerysetDates => {
            let Some((method_name, kind)) = django_queryset_method(db, env, bound_method) else {
                return Vec::new();
            };
            added_names_read(kind, method_name.as_str())
        }
        _ => return Vec::new(),
    };
    added_names(db, env, bound_method.self_instance(db)).spelled(db, read)
}

/// the names of the `F()` expressions among the arguments of a queryset method call, and the
/// strings its expressions read as `F()`s, `Lower("title")` and `Window(order_by="-title")` (see
/// [`expression_string_sources`]), a call of another queryset method among them left to that call
/// but for the `OuterRef()`s of the subquery it makes, which read the query outside it
struct Expressions<'a, 'b, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    expression_type: &'a dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    found: Vec<SourceString<'b>>,
    /// the names of the `OuterRef()`s of the subqueries among the arguments
    outer: Vec<&'b ast::ExprStringLiteral>,
}

impl<'b> Visitor<'b> for Expressions<'_, 'b, '_> {
    fn visit_expr(&mut self, expr: &'b ast::Expr) {
        match expr {
            ast::Expr::Call(call) => {
                match (self.expression_type)(&call.func) {
                    Some(Type::ClassLiteral(ClassLiteral::Static(class)))
                        if is_django_f(self.db, class) =>
                    {
                        if let Some(literal) = call
                            .arguments
                            .find_argument_value("name", 0)
                            .and_then(ast::Expr::as_string_literal_expr)
                        {
                            self.found.push(SourceString {
                                literal,
                                ordered: false,
                            });
                        }
                        return;
                    }
                    // a subquery's lookups are its own, but for the names of its `OuterRef()`s
                    Some(Type::BoundMethod(method))
                        if django_queryset_method(self.db, self.env, method).is_some() =>
                    {
                        let mut outer = OuterRefs {
                            db: self.db,
                            env: self.env,
                            expression_type: self.expression_type,
                            depth: 1,
                            found: Vec::new(),
                        };
                        outer.chain(expr);
                        self.outer.extend(outer.found);
                        return;
                    }
                    Some(Type::ClassLiteral(ClassLiteral::Static(class))) => {
                        self.found
                            .extend(expression_string_sources(self.db, class, call));
                    }
                    Some(Type::GenericAlias(alias))
                        if let Some(class) = alias.origin(self.db).as_static() =>
                    {
                        self.found
                            .extend(expression_string_sources(self.db, class, call));
                    }
                    _ => {}
                }
                walk_expr(self, expr);
            }
            // a function written in the arguments runs later, against whatever it is given
            ast::Expr::Lambda(_) => {}
            _ => walk_expr(self, expr),
        }
    }
}

/// the names of the `OuterRef()`s a subquery reads off the query `depth` queries outside it: an
/// `OuterRef()` of the subquery's own reads the query its queryset is given to, and one of a
/// subquery of it the query outside that one, as does an `OuterRef()` of an `OuterRef()`
struct OuterRefs<'a, 'b, 'db> {
    db: &'db dyn Db,
    env: &'a ProgramEnvironment<'db>,
    expression_type: &'a dyn Fn(&ast::Expr) -> Option<Type<'db>>,
    depth: usize,
    found: Vec<&'b ast::ExprStringLiteral>,
}

impl<'b> OuterRefs<'_, 'b, '_> {
    /// read the arguments of each queryset method of django's that the chain ending in `expr`
    /// calls, `Book.objects.filter(...).values(...)[:1]`
    fn chain(&mut self, mut expr: &'b ast::Expr) {
        loop {
            match expr {
                ast::Expr::Subscript(subscript) => expr = &subscript.value,
                ast::Expr::Call(call)
                    if let ast::Expr::Attribute(attribute) = &*call.func
                        && let Some(Type::BoundMethod(method)) =
                            (self.expression_type)(&call.func)
                        && django_queryset_method(self.db, self.env, method).is_some() =>
                {
                    for argument in &call.arguments.args {
                        self.visit_expr(argument);
                    }
                    for keyword in &call.arguments.keywords {
                        self.visit_expr(&keyword.value);
                    }
                    expr = &attribute.value;
                }
                _ => return,
            }
        }
    }
}

impl<'b> Visitor<'b> for OuterRefs<'_, 'b, '_> {
    fn visit_expr(&mut self, expr: &'b ast::Expr) {
        match expr {
            ast::Expr::Call(call) => match (self.expression_type)(&call.func) {
                Some(Type::ClassLiteral(ClassLiteral::Static(class)))
                    if is_django_expression(self.db, class, "OuterRef") =>
                {
                    let mut depth = 1;
                    let mut name = call.arguments.find_argument_value("name", 0);
                    // `OuterRef.resolve_expression` resolves an `OuterRef()` of an `OuterRef()`
                    // to the inner one, which the query outside resolves in turn
                    while let Some(ast::Expr::Call(inner)) = name
                        && let Some(Type::ClassLiteral(ClassLiteral::Static(class))) =
                            (self.expression_type)(&inner.func)
                        && is_django_expression(self.db, class, "OuterRef")
                    {
                        depth += 1;
                        name = inner.arguments.find_argument_value("name", 0);
                    }
                    if depth == self.depth
                        && let Some(literal) = name.and_then(ast::Expr::as_string_literal_expr)
                    {
                        self.found.push(literal);
                    }
                }
                Some(Type::BoundMethod(method))
                    if django_queryset_method(self.db, self.env, method).is_some() =>
                {
                    self.depth += 1;
                    self.chain(expr);
                    self.depth -= 1;
                }
                _ => walk_expr(self, expr),
            },
            ast::Expr::Lambda(_) => {}
            _ => walk_expr(self, expr),
        }
    }
}

/// whether `class` is django's `F` itself. a subclass of it, `OuterRef` among them, may resolve
/// its name against another query
fn is_django_f(db: &dyn Db, class: StaticClassLiteral<'_>) -> bool {
    is_django_expression(db, class, "F")
}

/// whether `class` is the class django's `django.db.models.expressions` declares as `name`
fn is_django_expression(db: &dyn Db, class: StaticClassLiteral<'_>, name: &str) -> bool {
    class.name(db) == name
        && file_to_module(db, class.program_file(db).resolver_file(db))
            .is_some_and(|module| module.name(db) == "django.db.models.expressions")
}

// ---------------------------------------------------------------------------
// what the editor offers
// ---------------------------------------------------------------------------

/// the names the segment of `string` starting `start` bytes into its value, read on `model`, may
/// be completed to, each with the type of what it names on the model where that is known, leaving
/// out `taken`. `read_on` is the model the whole string is read against
///
/// a name is one the reading of `string` takes there: the path up to and including it is read as
/// the code reading the string reads it, and a name it refuses is left out, unless the path may
/// go on through it to a name it takes, as `dates()` goes on through a relation to a date field
pub(in crate::types) fn field_candidates<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    string: &FieldString<'db>,
    read_on: StaticClassLiteral<'db>,
    start: usize,
    model: StaticClassLiteral<'db>,
    taken: &FxHashSet<&str>,
) -> Vec<(Name, Option<Type<'db>>)> {
    let Some(before) = string.value.get(..start) else {
        return Vec::new();
    };
    super::segment_names(db, env, model)
        .into_iter()
        .filter(|name| !taken.contains(name.as_str()))
        .filter(|name| {
            let mut visited = FxHashSet::from_iter([model]);
            string.takes(db, env, read_on, &format!("{before}{name}"), &mut visited)
        })
        .map(|name| {
            let ty = candidate_type(db, env, model, &name);
            (name, ty)
        })
        .collect()
}

/// the lookups and transforms the segment of `string` starting `start` bytes into its value may be
/// completed to, read against `read_on`: the names django takes after the field the path before
/// the segment reaches, each of them one the check takes there
pub(in crate::types) fn lookup_candidates<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    string: &FieldString<'db>,
    read_on: StaticClassLiteral<'db>,
    start: usize,
) -> Vec<Name> {
    let end = string.path_end();
    if end == PathEnd::Unchecked {
        return Vec::new();
    }
    let (Some(before), Some(after)) = (string.value.get(..start), string.value.get(start..)) else {
        return Vec::new();
    };
    let Some(path) = string.unprefixed(before).strip_suffix("__") else {
        return Vec::new();
    };
    let last = !after.contains("__");
    super::lookup_names_after(db, env, read_on, path, end, last)
        .into_iter()
        .filter(|name| {
            let mut visited = FxHashSet::from_iter([read_on]);
            string.takes(db, env, read_on, &format!("{before}{name}"), &mut visited)
        })
        .collect()
}

/// the type of what `name` names on `model`: the field's declared type, or else the type of the
/// attribute of its instances. `None` for a name that is neither, a reverse relation's query name
fn candidate_type<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<Type<'db>> {
    if let Some(field) = model.fields(db, None, CodeGeneratorKind::Django).get(name) {
        return Some(field.declared_ty);
    }
    Type::instance(db, env, model.default_specialization(db))
        .member(db, env, name)
        .place
        .ignore_possibly_undefined()
}

/// the declaration of the field `model` declares, or inherits, as `name`, with its type
pub(in crate::types) fn field_declaration<'db>(
    db: &'db dyn Db,
    model: StaticClassLiteral<'db>,
    name: &str,
) -> Option<(ty_python_core::definition::Definition<'db>, Type<'db>)> {
    let field = model
        .fields(db, None, CodeGeneratorKind::Django)
        .get(name)?;
    Some((field.first_declaration?, field.declared_ty))
}

/// whether the field `model` declares, or inherits, as `name` is editable, `None` when that
/// can't be told
fn field_is_editable(db: &dyn Db, model: StaticClassLiteral<'_>, name: &str) -> Option<bool> {
    let (field, _) = field_declaration(db, model, name)?;
    let module = ruff_db::parsed::parsed_module(db, field.python_file(db)).load(db);
    super::field_facts(db, field, &module).editable
}

/// whether the declaration `field` of `model` is of a field django gives `null=True`
pub(in crate::types) fn field_is_null<'db>(
    db: &'db dyn Db,
    field: ty_python_core::definition::Definition<'db>,
) -> bool {
    let module = ruff_db::parsed::parsed_module(db, field.python_file(db)).load(db);
    super::field_facts(db, field, &module).null
}

/// whether `name` is among the `declared_fields` of `form`, as django's
/// `DeclarativeFieldsMetaclass` collects them: walking the mro from `object`, a class binding
/// `name` to a form field adds it and one binding it to `None` takes it out, and any other
/// binding leaves it as it was. `None` where a binding that decides it can't be read
fn form_declares<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    form: StaticClassLiteral<'db>,
    name: &str,
) -> Option<bool> {
    for class in form.iter_mro(db, None) {
        let class = match class {
            ClassBase::Class(class) => class.class_literal(db).as_static()?,
            ClassBase::Generic | ClassBase::Protocol => continue,
            _ => return None,
        };
        let Some(bound) = own_binding(db, env, class, name).ok()? else {
            continue;
        };
        if bound.is_none(db) {
            return Some(false);
        }
        if instance_of(db, env, bound, "django.forms.fields", "Field")? {
            return Some(true);
        }
    }
    Some(false)
}

/// whether `name` is among the `declared_filters` of `filterset`, as django-filter's
/// `FilterSetMetaclass` collects them: a filter its own body binds, or else, where its body
/// binds `name` to nothing at all, one a base declares, the first base first. `None` where a
/// binding that decides it can't be read
fn filterset_declares<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    filterset: StaticClassLiteral<'db>,
    name: &str,
) -> Option<bool> {
    if let Some(bound) = own_binding(db, env, filterset, name).ok()? {
        return instance_of(db, env, bound, "django_filters.filters", "Filter");
    }
    let mut undetermined = false;
    for base in filterset.explicit_bases(db) {
        let Some(base) = base.as_class_literal().and_then(ClassLiteral::as_static) else {
            undetermined = true;
            continue;
        };
        // only a filterset has `declared_filters`
        if !has_base_named(db, base, "django_filters.filterset", "BaseFilterSet") {
            continue;
        }
        match filterset_declares(db, env, base, name) {
            Some(true) => return Some(true),
            Some(false) => {}
            None => undetermined = true,
        }
    }
    (!undetermined).then_some(false)
}

/// whether `ty` is an instance of the class `module` declares as `name`, or of one deriving from
/// it. `None` where the type doesn't tell
fn instance_of<'db>(
    db: &'db dyn Db,
    env: &ProgramEnvironment<'db>,
    ty: Type<'db>,
    module: &str,
    name: &str,
) -> Option<bool> {
    match ty {
        Type::NominalInstance(instance) => Some(
            instance
                .class(db, env)
                .class_literal(db)
                .as_static()
                .is_some_and(|class| has_base_named(db, class, module, name)),
        ),
        Type::Union(union) => {
            let mut answers = union
                .elements(db)
                .iter()
                .map(|element| instance_of(db, env, *element, module, name));
            let first = answers.next()??;
            answers.all(|answer| answer == Some(first)).then_some(first)
        }
        Type::Dynamic(_) | Type::Intersection(_) | Type::TypeVar(_) => None,
        _ => Some(false),
    }
}

/// whether the body of `class`, or of a class it derives from, binds `name`
fn class_binds(db: &dyn Db, class: StaticClassLiteral<'_>, name: &str) -> bool {
    class
        .iter_mro(db, None)
        .filter_map(ClassBase::into_class)
        .filter_map(|base| base.class_literal(db).as_static())
        .any(|base| {
            place_table(db, base.body_scope(db))
                .symbol_id(name)
                .is_some()
        })
}
