//! navigation from a string that names a pytest fixture: an argument of a `usefixtures` mark or
//! of `request.getfixturevalue`, or a name a `parametrize` mark passes to a fixture with
//! `indirect`
//!
//! ```py
//! @pytest.mark.usefixtures("database")
//! @pytest.mark.parametrize("cache", [1], indirect=True)
//! def test_query(request, cache):
//!     request.getfixturevalue("backend")
//! ```
//!
//! each lands on the fixtures pytest finds for the name for the tests or the fixture the string
//! asks on behalf of, as a parameter of that name would (see
//! [`ty_python_semantic::literal_fixture_requests()`])

use ruff_db::files::FileRange;
use ruff_db::parsed::parsed_module;
use ruff_python_ast::name::Name;
use ruff_python_ast::token::TokenKind;
use ruff_text_size::{TextRange, TextSize};
use ty_python_core::ProgramFile;
use ty_python_semantic::{
    FixtureExposure, ResolvedDefinition, TypeQualifiers, indirect_fixture_requests,
    literal_fixture_request_type, literal_fixture_requests, literal_fixture_string_at,
};

use crate::docstring::Docstring;
use crate::goto::Definitions;
use crate::hover::HoverContent;
use crate::references::{FixtureReferenceTarget, ReferencesMode};
use crate::{Db, NavigationTargets, RangedValue, ReferenceTarget};

/// a string naming a fixture, with what pytest finds for it
pub(crate) struct FixtureString<'db> {
    file: ProgramFile<'db>,
    /// the string's content, or the name in it a `parametrize` mark passes
    range: TextRange,
    /// the name it spells, its escapes read
    name: Name,
    /// the exposures of the fixtures pytest finds under the name, none where it finds no fixture
    /// the checker reads, as for a name a `parametrize` mark passes a test directly
    exposures: Vec<FixtureExposure<'db>>,
}

/// the string of `file` at `offset` that names a fixture, when there is one
pub(crate) fn fixture_string_at<'db>(
    db: &'db dyn Db,
    file: ProgramFile<'db>,
    offset: TextSize,
) -> Option<FixtureString<'db>> {
    // what asks for fixtures is read for the whole module at once, which a position outside a
    // string has no need of
    let module = parsed_module(db, file.python_file(db)).load(db);
    if !module
        .tokens(db)
        .at_offset(offset)
        .any(|token| token.kind() == TokenKind::String)
    {
        return None;
    }
    if let Some(request) = literal_fixture_requests(db, file)
        .iter()
        .chain(indirect_fixture_requests(db, file))
        .find(|request| request.range().contains_inclusive(offset))
    {
        let exposures = request
            .exposures()
            .iter()
            .filter(|exposure| exposure.name() == request.name())
            .cloned()
            .collect();
        return Some(FixtureString {
            file,
            range: request.range(),
            name: request.name().clone(),
            exposures,
        });
    }
    let (range, name) = literal_fixture_string_at(db, file, offset)?;
    Some(FixtureString {
        file,
        range,
        name,
        exposures: Vec::new(),
    })
}

impl<'db> FixtureString<'db> {
    /// the functions that declare the fixtures
    fn definitions(&self) -> Definitions<'db> {
        Definitions::new(
            self.exposures
                .iter()
                .map(|exposure| ResolvedDefinition::Definition(exposure.fixture()))
                .collect(),
        )
    }

    /// where a go to definition lands: the functions that declare the fixtures, `None` where
    /// pytest finds none the checker reads
    pub(crate) fn goto_definition(
        &self,
        db: &'db dyn Db,
    ) -> Option<RangedValue<NavigationTargets>> {
        if self.exposures.is_empty() {
            return None;
        }
        Some(RangedValue {
            range: FileRange::new(self.file.file(db), self.range),
            value: self.definitions().map_stubs(db).into_navigation_targets(db),
        })
    }

    /// the string's range, the name in it a hover is about
    pub(crate) fn range(&self) -> TextRange {
        self.range
    }

    /// what a hover shows: what the string is given, as a parameter of the name would be, and what
    /// the function of each fixture pytest may find for it documents
    pub(crate) fn hover_contents(&self, db: &'db dyn Db) -> Vec<HoverContent<'db>> {
        let mut contents = Vec::new();
        if let Some(ty) = literal_fixture_request_type(db, self.file, self.range) {
            contents.push(HoverContent::Type {
                ty,
                variance: None,
                qualifiers: TypeQualifiers::empty(),
            });
        }
        let mut docstrings: Vec<Docstring> = Vec::new();
        for exposure in &self.exposures {
            let definition =
                Definitions::new(vec![ResolvedDefinition::Definition(exposure.fixture())]);
            if let Some(docstring) = definition.docstring(db)
                && !docstrings.contains(&docstring)
            {
                docstrings.push(docstring);
            }
        }
        contents.extend(docstrings.into_iter().map(HoverContent::Docstring));
        contents
    }

    /// every request of the fixtures, and their declarations, `None` where pytest finds none the
    /// checker reads
    pub(crate) fn references(
        &self,
        db: &'db dyn Db,
        mode: ReferencesMode,
    ) -> Option<Vec<ReferenceTarget>> {
        if self.exposures.is_empty() {
            return None;
        }
        FixtureReferenceTarget::from_exposures(db, &self.name, &self.exposures)
            .references(db, self.file, mode)
    }
}
