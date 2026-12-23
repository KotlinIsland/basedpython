//! Exclude filter supporting gitignore-like globs.
//!
//! * `src` excludes a file or directory named `src` anywhere in the path.
//! * `/src/` excludes a directory named `src` at the root of the path.
//! * `/src` excludes a directory or file named `src` at the root of the path.
//! * `/src/**` excludes all files and directories inside a directory named `src` but not `src` itself.
//! * `!src` allows a file or directory named `src` anywhere in the path

use std::fmt::Formatter;
use std::sync::Arc;

use globset::{Candidate, Glob, GlobBuilder, GlobSet, GlobSetBuilder};
use regex_automata::util::pool::Pool;
use ruff_db::system::SystemPath;

use crate::GlobFilterCheckMode;
use crate::glob::portable::AbsolutePortableGlobPattern;

/// A filter for gitignore-like globs that excludes files and directories.
///
/// # Equality
///
/// Two filters are equal if they're constructed from the same absolute globs (including order).
/// Two filters that exclude the exact same files but were constructed from different patterns aren't considered
/// equal.
#[derive(Clone, Debug, PartialEq, Eq, get_size2::GetSize)]
pub(crate) struct ExcludeFilter {
    ignore: Gitignore,
}

impl ExcludeFilter {
    /// Returns `true` if the path to a directory is definitely excluded and `false` otherwise.
    pub(crate) fn match_directory(&self, path: &SystemPath, mode: GlobFilterCheckMode) -> bool {
        self.matches(path, mode, true)
    }

    /// Returns `true` if the path to a file is definitely excluded and `false` otherwise.
    pub(crate) fn match_file(&self, path: &SystemPath, mode: GlobFilterCheckMode) -> bool {
        self.matches(path, mode, false)
    }

    fn matches(&self, path: &SystemPath, mode: GlobFilterCheckMode, directory: bool) -> bool {
        // If the path is excluded, return `ignore`
        if self.ignore.matched(path, directory).is_ignore() {
            return true;
        }

        match mode {
            GlobFilterCheckMode::TopDown => {
                // No hit or an allow hit means the file or directory is not excluded.
                false
            }
            GlobFilterCheckMode::WalkRoot | GlobFilterCheckMode::Adhoc => {
                // If the path is allowlisted or there's no hit, try the parent to ensure we don't return false
                // for a folder where there's an exclude for a parent.
                path.ancestors()
                    .skip(1)
                    .any(|ancestor| self.ignore.matched(ancestor, true).is_ignore())
            }
        }
    }
}

impl std::fmt::Display for ExcludeFilter {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(&self.ignore.globs).finish()
    }
}

pub(crate) struct ExcludeFilterBuilder {
    ignore: GitignoreBuilder,
}

impl ExcludeFilterBuilder {
    pub(crate) fn new() -> Self {
        Self {
            ignore: GitignoreBuilder::new(),
        }
    }

    pub(crate) fn add(
        &mut self,
        pattern: &AbsolutePortableGlobPattern,
    ) -> Result<&mut Self, globset::Error> {
        self.ignore.add(pattern)?;

        Ok(self)
    }

    pub(crate) fn build(self) -> Result<ExcludeFilter, globset::Error> {
        Ok(ExcludeFilter {
            ignore: self.ignore.build()?,
        })
    }
}

/// Matcher for gitignore like globs.
///
/// This code is our own vendored copy of the ignore's crate `Gitignore` type.
///
/// The differences with the ignore's crate version are:
///
/// * All globs are anchored. `src` matches `./src` only and not `**/src` to be consistent with `include`.
/// * It makes use of the fact that all our globs are absolute. This simplifies the implementation a fair bit.
///   Making globs absolute is also motivated by the fact that the globs can come from both the CLI and configuration files,
///   where the paths are anchored relative to the current working directory or the project root respectively.
/// * It uses [`globset::Error`] over the ignore's crate `Error` type.
/// * Removes supported for commented lines, because the patterns aren't read
///   from a `.gitignore` file. This removes the need to escape `#` for file names starting with `#`,
///
/// You can find the original source on [GitHub](https://github.com/BurntSushi/ripgrep/blob/cbc598f245f3c157a872b69102653e2e349b6d92/crates/ignore/src/gitignore.rs#L81).
///
/// # Equality
///
/// Two ignore matchers are only equal if they're constructed from the same absolute globs (including order).
/// Two matchers that were constructed from different patterns but result in
/// including the same files don't compare equal.
#[derive(Clone, get_size2::GetSize)]
struct Gitignore {
    globs: Vec<IgnoreGlob>,

    /// What a directory is matched against: every glob.
    directories: IgnoreSet,

    /// What a file is matched against: the globs that can match one. Most projects only have the
    /// default excludes, nearly all of which name directories, and a walk meets far more files than
    /// directories, so matching each file against every glob would be a waste.
    files: IgnoreSet,

    #[get_size(ignore)]
    matches: Arc<Pool<Vec<usize>>>,
}

impl Gitignore {
    /// Returns whether the given path (file or directory) matched a pattern in
    /// this gitignore matcher.
    ///
    /// `is_dir` should be true if the path refers to a directory and false
    /// otherwise.
    ///
    /// The path must be absolute or it will only match prefix-wildcard patterns.
    fn matched(&self, path: &SystemPath, is_dir: bool) -> Match {
        let set = if is_dir {
            &self.directories
        } else {
            &self.files
        };
        if set.globs.is_empty() {
            return Match::None;
        }

        let mut matches = self.matches.get();
        set.globs
            .matches_candidate_into(&Candidate::new(path), &mut matches);
        // The last matching glob wins.
        match matches.last() {
            Some(&index) if set.is_allow[index] => Match::Allow,
            Some(_) => Match::Ignore,
            None => Match::None,
        }
    }
}

impl std::fmt::Debug for Gitignore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Gitignore")
            .field(&self.globs)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Gitignore {
    fn eq(&self, other: &Self) -> bool {
        self.globs == other.globs
    }
}

impl Eq for Gitignore {}

/// The globs of a [`Gitignore`] that apply to one kind of path.
#[derive(Clone, get_size2::GetSize)]
struct IgnoreSet {
    #[get_size(ignore)]
    globs: GlobSet,

    /// Whether each glob of `globs` allows the paths it matches rather than ignoring them.
    is_allow: Box<[bool]>,
}

impl IgnoreSet {
    fn new<'a>(
        globs: impl Iterator<Item = (&'a Glob, &'a IgnoreGlob)>,
    ) -> Result<Self, globset::Error> {
        let mut builder = GlobSetBuilder::new();
        let mut is_allow = Vec::new();
        for (glob, ignore) in globs {
            builder.add(glob.clone());
            is_allow.push(ignore.is_allow);
        }

        Ok(Self {
            globs: builder.build()?,
            is_allow: is_allow.into_boxed_slice(),
        })
    }
}

#[derive(Copy, Clone, Debug)]
enum Match {
    /// The path matches no pattern.
    None,

    /// The path matches an ignore pattern (a positive pattern)
    /// It should be ignored.
    Ignore,

    /// The path matches an allow pattern (a negative pattern).
    /// It should not be ignored.
    Allow,
}

impl Match {
    const fn is_ignore(self) -> bool {
        matches!(self, Match::Ignore)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
struct IgnoreGlob {
    /// The original absolute glob, before removing negation or a trailing slash.
    original: String,

    /// This is a pattern allowing a path (it starts with a `!`, possibly undoing a previous ignore)
    is_allow: bool,

    /// Whether this pattern only matches directories.
    is_only_dir: bool,
}

/// Builds a matcher for git-ignore like globs.
///
/// All globs need to use absolute paths, unless they're unanchored (contain no `/`).
#[derive(Clone, Debug)]
struct GitignoreBuilder {
    /// The glob each entry of `globs` was parsed into.
    parsed: Vec<Glob>,
    globs: Vec<IgnoreGlob>,
}

impl GitignoreBuilder {
    /// Create a new builder for a gitignore file.
    fn new() -> GitignoreBuilder {
        GitignoreBuilder {
            parsed: vec![],
            globs: vec![],
        }
    }

    /// Builds a new matcher from the globs added so far.
    ///
    /// Once a matcher is built, no new globs can be added to it.
    fn build(&self) -> Result<Gitignore, globset::Error> {
        let globs = || self.parsed.iter().zip(&self.globs);

        Ok(Gitignore {
            directories: IgnoreSet::new(globs())?,
            files: IgnoreSet::new(globs().filter(|(_, glob)| !glob.is_only_dir))?,
            globs: self.globs.clone(),
            matches: Arc::new(Pool::new(Vec::new)),
        })
    }

    /// Adds a gitignore like glob pattern to this builder.
    ///
    /// If the pattern could not be parsed as a glob, then an error is returned.
    fn add(
        &mut self,
        pattern: &AbsolutePortableGlobPattern,
    ) -> Result<&mut GitignoreBuilder, globset::Error> {
        let mut glob = IgnoreGlob {
            original: pattern.absolute().to_string(),
            is_allow: false,
            is_only_dir: false,
        };

        let mut pattern = pattern.absolute();

        // File names starting with `!` are escaped with a backslash. Strip the backslash.
        // This is not a negated pattern!
        if pattern.starts_with("\\!") {
            pattern = &pattern[1..];
        } else if let Some(after) = pattern.strip_prefix("!") {
            glob.is_allow = true;
            pattern = after;
        }

        // If it ends with a slash, then this should only match directories,
        // but the slash should otherwise not be used while globbing.
        if let Some(before) = pattern.strip_suffix('/') {
            glob.is_only_dir = true;
            pattern = before;
        }

        let mut actual = pattern.to_string();

        // If the glob ends with `/**`, then we should only match everything
        // inside a directory, but not the directory itself. Standard globs
        // will match the directory. So we add `/*` to force the issue.
        if actual.ends_with("/**") {
            actual = format!("{actual}/*");
        }

        let parsed = GlobBuilder::new(&actual)
            .literal_separator(true)
            // No need to support Windows-style paths, so the backslash can be used an escape.
            .backslash_escape(true)
            .build()?;

        self.parsed.push(parsed);
        self.globs.push(glob);

        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use ruff_db::system::SystemPath;

    use crate::GlobFilterCheckMode;
    use crate::glob::exclude::{ExcludeFilter, ExcludeFilterBuilder};
    use crate::glob::{PortableGlobKind, PortableGlobPattern};
    use crate::metadata::options::DEFAULT_SRC_EXCLUDES;

    /// Builds an exclude filter the same way `build_exclude_filter` does: the defaults first,
    /// then the user's patterns, both anchored at the project root.
    fn filter_with_defaults(
        user_patterns: impl IntoIterator<Item = &'static str>,
    ) -> ExcludeFilter {
        let mut builder = ExcludeFilterBuilder::new();

        for pattern in DEFAULT_SRC_EXCLUDES {
            builder
                .add(
                    &PortableGlobPattern::parse(pattern, PortableGlobKind::Exclude)
                        .unwrap()
                        .into_absolute("/project"),
                )
                .unwrap();
        }

        for pattern in user_patterns {
            builder
                .add(
                    &PortableGlobPattern::parse(pattern, PortableGlobKind::Exclude)
                        .unwrap()
                        .into_absolute("/project"),
                )
                .unwrap();
        }

        builder.build().unwrap()
    }

    #[track_caller]
    fn assert_excluded(patterns: impl IntoIterator<Item = &'static str>, path: &str) {
        let filter = filter_with_defaults(patterns);
        assert!(
            filter.match_directory(SystemPath::new(path), GlobFilterCheckMode::TopDown),
            "`{path}` should be excluded"
        );
    }

    #[track_caller]
    fn assert_not_excluded(patterns: impl IntoIterator<Item = &'static str>, path: &str) {
        let filter = filter_with_defaults(patterns);
        assert!(
            !filter.match_directory(SystemPath::new(path), GlobFilterCheckMode::TopDown),
            "`{path}` should not be excluded"
        );
    }

    /// The default excludes that name a file match one, and those that name a directory do not. As
    /// for a directory, the last pattern that matches decides, and a pattern that only matches
    /// directories, whether it excludes or negates, has no say about a file.
    #[test]
    fn a_file_is_matched_by_the_patterns_that_can_name_one() {
        let excluded = |patterns: &[&'static str], path: &str| {
            filter_with_defaults(patterns.iter().copied())
                .match_file(SystemPath::new(path), GlobFilterCheckMode::TopDown)
        };

        assert!(excluded(&[], "/project/.DS_Store"));
        assert!(excluded(&[], "/project/src/pkg/.DS_Store"));
        assert!(excluded(&[], "/project/src/pkg/Thumbs.db"));
        assert!(!excluded(&[], "/project/src/pkg/.gitignore"));
        assert!(!excluded(&[], "/project/dist"));

        assert!(!excluded(&["!**/.DS_Store"], "/project/src/.DS_Store"));
        assert!(excluded(&["!**/.DS_Store"], "/project/src/Thumbs.db"));
        assert!(excluded(&["!**/.DS_Store/"], "/project/src/.DS_Store"));
        assert!(excluded(&["!dist/", "dist"], "/project/dist"));
        assert!(!excluded(&["dist", "!dist", "dist/"], "/project/dist"));
    }

    /// A negation that names the directory itself re-includes it, whichever way it's spelled.
    #[test]
    fn negation_re_includes_a_default_excluded_directory() {
        assert_excluded([], "/project/dist");

        assert_not_excluded(["!dist"], "/project/dist");
        assert_not_excluded(["!dist/"], "/project/dist");
        assert_not_excluded(["!**/dist/"], "/project/dist");
        assert_not_excluded(["!./dist"], "/project/dist");
        assert_not_excluded(["!/project/dist"], "/project/dist");
    }

    /// Patterns are anchored at the project root, so an unqualified negation doesn't reach a
    /// nested directory of the same name. `**/` does.
    #[test]
    fn negation_of_a_nested_directory_needs_a_wildcard() {
        assert_excluded(["!dist"], "/project/pkg/dist");
        assert_not_excluded(["!**/dist/"], "/project/pkg/dist");
    }

    /// `dist/**` names the contents of `dist`, not `dist` itself, so negating it leaves the
    /// directory excluded and the contents out of reach.
    #[test]
    fn negating_the_contents_leaves_the_directory_excluded() {
        assert_excluded(["!dist/**"], "/project/dist");
    }

    #[test]
    fn equality_accounts_for_pattern_root() -> anyhow::Result<()> {
        let build = |root| -> anyhow::Result<ExcludeFilter> {
            let mut builder = ExcludeFilterBuilder::new();
            builder.add(
                &PortableGlobPattern::parse("**/.venv/", PortableGlobKind::Exclude)?
                    .into_absolute(root),
            )?;
            Ok(builder.build()?)
        };
        let member = build("/workspace/project")?;
        let workspace = build("/workspace")?;
        let environment = SystemPath::new("/workspace/.venv");

        assert!(!member.match_directory(environment, GlobFilterCheckMode::Adhoc));
        assert!(workspace.match_directory(environment, GlobFilterCheckMode::Adhoc));
        assert_ne!(member, workspace);
        assert_eq!(workspace, build("/workspace")?);
        Ok(())
    }
}
