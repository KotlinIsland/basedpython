//! what a route takes when django reverses it
//!
//! `reverse("detail", kwargs={"pk": 1})` is answered from the pattern the route
//! is written with, and from every pattern it is included under: django joins
//! them into one regular expression and reads the groups it captures off it.
//! the arguments have to be the captures of one way through the expression's
//! optional groups: as many of them where they are given by position, and
//! their names where they are given by name, the keys of a pattern's own
//! `kwargs` being free to give or leave out
//!
//! only the count and the names are read here. a value a converter or a group
//! would refuse is django's to say, and so is everything about an expression
//! this doesn't read the way django's own reader does: it is kept as one that
//! may take anything

use compact_str::{CompactString, ToCompactString};

/// a group a pattern captures
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Capture {
    Named(CompactString),
    /// a group without a name, which django reverses under `_0`, `_1`, …
    Positional,
}

/// how many ways through a pattern's optional groups are followed
const MAX_ALTERNATIVES: usize = 32;

/// how many times a counted repetition of a group is written out
const MAX_REPETITIONS: usize = 4;

/// the groups a pattern captures: one list for each way through its optional groups
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Captures {
    Known(Vec<Vec<Capture>>),
    Unknown,
}

impl Captures {
    /// a pattern that captures nothing
    pub(super) fn none() -> Self {
        Self::Known(vec![Vec::new()])
    }

    /// what a pattern captures that is this one followed by `next`
    pub(super) fn then(&self, next: &Self) -> Self {
        let (Self::Known(first), Self::Known(second)) = (self, next) else {
            return Self::Unknown;
        };
        if first.len() * second.len() > MAX_ALTERNATIVES {
            return Self::Unknown;
        }

        Self::Known(
            first
                .iter()
                .flat_map(|head| {
                    second
                        .iter()
                        .map(move |tail| head.iter().chain(tail).cloned().collect())
                })
                .collect(),
        )
    }

    /// what a pattern captures that is this one or nothing
    fn or_nothing(self) -> Self {
        match self {
            Self::Known(mut alternatives) => {
                if !alternatives.iter().any(Vec::is_empty) {
                    alternatives.push(Vec::new());
                }
                Self::Known(alternatives)
            }
            Self::Unknown => Self::Unknown,
        }
    }

    fn captures_nothing(&self) -> bool {
        matches!(self, Self::Known(alternatives) if alternatives.iter().all(Vec::is_empty))
    }

    /// the captures of a `path()` route: its `<converter:name>` parts, which
    /// django finds with `<(?:(?P<converter>[^>:]+):)?(?P<parameter>[^>]+)>`
    pub(super) fn of_route(route: &str) -> Self {
        let mut captures = Vec::new();
        let mut rest = route;

        while let Some(open) = rest.find('<') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('>') else {
                break;
            };
            if close == 0 {
                rest = after;
                continue;
            }

            let part = &after[..close];
            let parameter = match part.split_once(':') {
                Some((converter, parameter)) if !converter.is_empty() && !parameter.is_empty() => {
                    parameter
                }
                _ => part,
            };
            captures.push(Capture::Named(parameter.to_compact_string()));
            rest = &after[close + 1..];
        }

        Self::Known(vec![captures])
    }

    /// the captures of a `re_path()` expression, read the way django's
    /// `regex_helper.normalize()` reads it, and unknown wherever that reader
    /// does something this one doesn't follow it in
    ///
    /// `prefix` says the expression is one other patterns are included under.
    /// django stops reading at a `$`, so what follows one captures nothing, and
    /// under an include that is everything the included patterns are
    pub(super) fn of_regex(regex: &str, prefix: bool) -> Self {
        let mut parser = Regex {
            units: units(regex),
            at: 0,
        };
        let captures = parser.sequence(false).unwrap_or(Self::Unknown);

        if prefix && parser.units.contains(&Unit::Plain('$')) {
            return Self::Unknown;
        }
        captures
    }
}

/// a character of an expression, or an escaped one
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Plain(char),
    Escaped(char),
}

/// the escapes django's reader drops, each of which matches no character
const DROPPED_ESCAPES: [char; 4] = ['A', 'b', 'B', 'Z'];

fn units(regex: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut characters = regex.chars();

    while let Some(character) = characters.next() {
        if character != '\\' {
            units.push(Unit::Plain(character));
        } else if let Some(escaped) = characters.next()
            && !DROPPED_ESCAPES.contains(&escaped)
        {
            units.push(Unit::Escaped(escaped));
        }
    }

    units
}

struct Regex {
    units: Vec<Unit>,
    at: usize,
}

impl Regex {
    fn next(&mut self) -> Option<Unit> {
        let unit = self.units.get(self.at).copied();
        self.at += 1;
        unit
    }

    fn peek(&self) -> Option<Unit> {
        self.units.get(self.at).copied()
    }

    /// the captures of the expression up to its end, or up to the `)` that
    /// closes the non-capturing group it is read inside of
    ///
    /// `None` is an expression that isn't read
    fn sequence(&mut self, grouped: bool) -> Option<Captures> {
        // what each piece read so far captures, the last of them being the one a
        // quantifier applies to
        let mut pieces: Vec<Captures> = Vec::new();

        loop {
            let Some(unit) = self.next() else {
                if grouped {
                    return None;
                }
                break;
            };

            let piece = match unit {
                Unit::Escaped(_) => Captures::none(),
                Unit::Plain('^') => continue,
                // django reads nothing after a `$`
                Unit::Plain('$') => {
                    if grouped || self.peek().is_some() {
                        return None;
                    }
                    break;
                }
                Unit::Plain(')') => {
                    if !grouped {
                        return None;
                    }
                    break;
                }
                // django reads no expression that has one
                Unit::Plain('|') => return None,
                Unit::Plain('[') => {
                    self.class()?;
                    Captures::none()
                }
                Unit::Plain('(') => self.group()?,
                Unit::Plain(quantifier @ ('*' | '?' | '+' | '{')) => {
                    let least = self.quantifier(quantifier)?;
                    let quantified = pieces.pop()?;
                    match least {
                        0 => quantified.or_nothing(),
                        1 => quantified,
                        _ if quantified.captures_nothing() => quantified,
                        _ if least <= MAX_REPETITIONS => (1..least)
                            .fold(quantified.clone(), |repeated, _| repeated.then(&quantified)),
                        _ => return None,
                    }
                }
                Unit::Plain(_) => Captures::none(),
            };
            pieces.push(piece);
        }

        Some(
            pieces
                .iter()
                .fold(Captures::none(), |read, piece| read.then(piece)),
        )
    }

    /// skip a character class, whose first character is taken as it is
    fn class(&mut self) -> Option<()> {
        self.next()?;
        loop {
            if self.next()? == Unit::Plain(']') {
                return Some(());
            }
        }
    }

    /// what the group captures whose `(` was just read
    fn group(&mut self) -> Option<Captures> {
        let first = self.peek()?;
        // django looks for the end of a group after its first character
        if first == Unit::Plain(')') {
            return None;
        }
        if first != Unit::Plain('?') {
            self.skip_group()?;
            return Some(Captures::Known(vec![vec![Capture::Positional]]));
        }
        self.next();

        match self.next()? {
            Unit::Plain(':') => self.sequence(true),
            Unit::Plain('P') => {
                if self.next()? != Unit::Plain('<') {
                    return None;
                }
                let mut name = CompactString::default();
                loop {
                    match self.next()? {
                        Unit::Plain('>') => break,
                        Unit::Plain(character) | Unit::Escaped(character) => name.push(character),
                    }
                }
                self.skip_group()?;
                Some(Captures::Known(vec![vec![Capture::Named(name)]]))
            }
            _ => None,
        }
    }

    /// skip to the `)` that closes a capturing group, which django finds by
    /// counting parentheses
    ///
    /// it counts the ones in a character class too, where they open and close
    /// nothing, so a group with such a class isn't read
    fn skip_group(&mut self) -> Option<()> {
        let mut nesting = 0usize;

        loop {
            match self.next()? {
                Unit::Plain('[') => {
                    let start = self.at;
                    self.class()?;
                    if self.units[start..self.at]
                        .iter()
                        .any(|unit| matches!(unit, Unit::Plain('(' | ')')))
                    {
                        return None;
                    }
                }
                Unit::Plain('(') => nesting += 1,
                Unit::Plain(')') => {
                    if nesting == 0 {
                        return Some(());
                    }
                    nesting -= 1;
                }
                _ => {}
            }
        }
    }

    /// the least number of times the quantifier that starts with `first` lets
    /// what it follows repeat
    fn quantifier(&mut self, first: char) -> Option<usize> {
        let least = match first {
            '+' => 1,
            '{' => {
                let mut counts = String::new();
                loop {
                    match self.next()? {
                        Unit::Plain('}') => break,
                        Unit::Plain(character) => counts.push(character),
                        Unit::Escaped(_) => return None,
                    }
                }
                let (least, _) = counts.split_once(',').unwrap_or((&counts, ""));
                least.parse().ok()?
            }
            _ => 0,
        };

        // a `?` after it makes it lazy, and another quantifier is not followed
        match self.peek() {
            Some(Unit::Plain('?')) => {
                self.next();
            }
            Some(Unit::Plain('*' | '+' | '{')) => return None,
            _ => {}
        }

        Some(least)
    }
}

/// the keys of the `kwargs` a pattern is given, each of which a reverse may
/// name or leave out
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) enum Defaults {
    Known(Vec<CompactString>),
    Unknown,
}

impl Defaults {
    fn with(&self, more: &Self) -> Self {
        match (self, more) {
            (Self::Known(first), Self::Known(second)) => {
                Self::Known(first.iter().chain(second).cloned().collect())
            }
            _ => Self::Unknown,
        }
    }
}

/// what a reverse of a route may be given
#[derive(Debug, Clone, PartialEq, Eq, get_size2::GetSize)]
pub(super) struct Takes {
    pub(super) captures: Captures,
    pub(super) defaults: Defaults,
}

impl Takes {
    /// what a route takes that is included, without a namespace, under a
    /// pattern taking this
    pub(super) fn then(&self, included: &Self) -> Self {
        Self {
            captures: self.captures.then(&included.captures),
            defaults: self.defaults.with(&included.defaults),
        }
    }

    /// whether django reverses the route with `given`, or `None` where what the
    /// route takes isn't known
    pub(super) fn accepts(&self, given: &Given) -> Option<bool> {
        let Captures::Known(alternatives) = &self.captures else {
            return None;
        };

        match given {
            Given::ByPosition(count) => Some(
                alternatives
                    .iter()
                    .any(|alternative| alternative.len() == *count),
            ),
            Given::ByName(names) => {
                let Defaults::Known(defaults) = &self.defaults else {
                    return None;
                };
                // a group without a name can be given under the name django
                // makes up for it, which is counted in a way this doesn't follow
                if names.iter().chain(defaults).any(|name| is_made_up(name))
                    && alternatives
                        .iter()
                        .any(|alternative| alternative.contains(&Capture::Positional))
                {
                    return None;
                }

                Some(alternatives.iter().any(|alternative| {
                    alternative.iter().all(|capture| match capture {
                        Capture::Named(name) => names.contains(name) || defaults.contains(name),
                        Capture::Positional => false,
                    }) && names.iter().all(|name| {
                        defaults.contains(name)
                            || alternative.iter().any(
                                |capture| matches!(capture, Capture::Named(taken) if taken == name),
                            )
                    })
                }))
            }
        }
    }
}

/// whether `name` is spelt the way django names a group that has no name: `_0`
fn is_made_up(name: &str) -> bool {
    name.strip_prefix('_').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// the arguments a reverse is given: some by position, or any number by name
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Given {
    ByPosition(usize),
    ByName(Vec<CompactString>),
}

/// why none of `routes`, which all know what they take, takes `given`
pub(super) fn complaint(routes: &[Takes], given: &Given) -> String {
    let alternatives = || {
        routes.iter().flat_map(|route| match &route.captures {
            Captures::Known(alternatives) => alternatives.as_slice(),
            Captures::Unknown => &[],
        })
    };
    let mut counts: Vec<usize> = alternatives().map(Vec::len).collect();
    counts.sort_unstable();
    counts.dedup();
    let taken = match counts.as_slice() {
        [] => String::new(),
        [count] => format!("{count} argument{}", if *count == 1 { "" } else { "s" }),
        [first @ .., last] => format!(
            "{} or {last} arguments",
            first
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };

    match given {
        Given::ByPosition(count) => format!("takes {taken}, not {count}"),
        Given::ByName(names) => {
            let is_taken = |name: &CompactString| {
                alternatives()
                    .flatten()
                    .any(|capture| matches!(capture, Capture::Named(taken) if taken == name))
                    || routes.iter().any(
                        |route| matches!(&route.defaults, Defaults::Known(defaults) if defaults.contains(name)),
                    )
            };
            if alternatives().all(|alternative| alternative.contains(&Capture::Positional)) {
                return format!("takes {taken} by position");
            }
            if let Some(name) = names.iter().find(|name| !is_taken(name)) {
                return format!("takes no argument named `{name}`");
            }

            let missing = alternatives()
                .filter(|alternative| !alternative.contains(&Capture::Positional))
                .find_map(|alternative| {
                    alternative.iter().find_map(|capture| match capture {
                        Capture::Named(name) if !names.contains(name) => Some(name),
                        _ => None,
                    })
                });
            match missing {
                Some(name) => format!("needs an argument named `{name}`"),
                None => "is not reversed with these arguments".to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Capture, Captures};

    fn named(name: &str) -> Capture {
        Capture::Named(name.into())
    }

    fn known(alternatives: &[&[Capture]]) -> Captures {
        Captures::Known(
            alternatives
                .iter()
                .map(|captures| captures.to_vec())
                .collect(),
        )
    }

    #[test]
    fn a_route_captures_its_converter_parts() {
        assert_eq!(Captures::of_route("about/"), Captures::none());
        assert_eq!(
            Captures::of_route("<int:year>/<slug>/<path:rest>"),
            known(&[&[named("year"), named("slug"), named("rest")]])
        );
        // what django finds no part in
        assert_eq!(Captures::of_route("a<>b<c"), Captures::none());
    }

    #[test]
    fn an_expression_captures_its_groups() {
        for (regex, captures) in [
            (r"^about/$", Captures::none()),
            (r"^(?P<year>[0-9]{4})/$", known(&[&[named("year")]])),
            (
                r"^([0-9]+)/(?P<slug>[\w-]+)/$",
                known(&[&[Capture::Positional, named("slug")]]),
            ),
            // a group in a group is the outer one's
            (r"^(?P<a>(x|y)+)/$", known(&[&[named("a")]])),
            // an optional group is there or not
            (r"^(?:(?P<page>\d+)/)?$", known(&[&[named("page")], &[]])),
            (
                r"^(?P<a>\d+)(?:/(?P<b>\d+))?(?:/(?P<c>\d+))*$",
                known(&[
                    &[named("a"), named("b"), named("c")],
                    &[named("a"), named("b")],
                    &[named("a"), named("c")],
                    &[named("a")],
                ]),
            ),
            (
                r"^(\d)?x+y{2,3}[)(]\)$",
                known(&[&[Capture::Positional], &[]]),
            ),
            (
                r"^(\d){2}$",
                known(&[&[Capture::Positional, Capture::Positional]]),
            ),
            (r"^\A(?P<a>a)\Z", known(&[&[named("a")]])),
        ] {
            assert_eq!(Captures::of_regex(regex, false), captures, "{regex}");
        }
    }

    #[test]
    fn an_expression_django_reads_another_way_is_not_read() {
        for regex in [
            // an alternation
            r"^a/$|^b/(\d+)/$",
            r"^(?:a|(?P<b>b))/$",
            // a `$` that isn't the end
            r"^a/$(?P<b>b)",
            // flags, lookarounds, references
            r"(?i)^a/$",
            r"^(?=a)(?P<b>b)$",
            r"^(?P<a>a)(?P=a)$",
            // a group with a parenthesis in a class
            r"^(?P<a>[^)]+)/$",
            r"^([(]+)/$",
            // quantifiers this doesn't count
            r"^(a){2,}+$",
            r"^(a){,2}$",
            r"^(a){9}$",
            r"^*$",
            r"^()(a)$",
            // what isn't closed
            r"^(?P<a>a",
            r"^(?:a",
            r"^a)$",
            r"^[a",
        ] {
            assert_eq!(
                Captures::of_regex(regex, false),
                Captures::Unknown,
                "{regex}"
            );
        }

        // django reads nothing after a `$`, so not the patterns included under one
        assert_eq!(Captures::of_regex(r"^api/$", false), Captures::none());
        assert_eq!(Captures::of_regex(r"^api/$", true), Captures::Unknown);
    }
}
