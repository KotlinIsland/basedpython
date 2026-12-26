//! Checking a project's sources and turning the ones that pass into python.
//!
//! The one transpile path. `by run`, `by build`, `by transpile <dir>` and the
//! server's re-stage of an edit all arrive here, which is the point: two paths
//! could disagree about what a file lowers to, and a build tree whose modules were
//! written by one and re-staged by the other is a tree the debugger will refuse —
//! or worse, accept while the line table describes something else.
//!
//! Nothing here prints. Diagnostics come back as values, because a CLI renders
//! them to a terminal and a language server hands them to an editor, and a
//! pipeline that wrote to stderr could only ever serve the first.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use by_transforms::SoundnessPositions;
use by_transforms::columns::{Columns, LineColumns};
use by_transforms::config::Config;
use by_transforms::functions::{Functions, GeneratedFunction};
use rayon::iter::{
    IndexedParallelIterator, IntoParallelIterator, IntoParallelRefIterator, ParallelIterator,
};
use ruff_db::diagnostic::{Annotation, Diagnostic, DiagnosticId, Severity, Span};
use ruff_db::files::File;
use ruff_db::panic::PanicActivity;
use ruff_db::parsed::parsed_module;
use ruff_db::source::source_text;
use ruff_text_size::TextRange;
use ty_project::baseline::retain_visible_diagnostics;
use ty_project::metadata::options::{
    BuildSoundness, FloatLiteralLowering, Options, SoundnessPosition, SoundnessSet,
};
use ty_project::parallel::ParallelIteratorExt;
use ty_project::{Db as _, ProjectDatabase};
use ty_python_semantic::Db as _;

use crate::project::Rebuilder;
use crate::runtime::{RuntimeLayout, RuntimePackage};
use crate::sourcemap::py_str_literal;
use crate::staging::{portable, transpiled_module_path};

/// How much of the check outcome blocks emitting output.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CheckGate {
    /// only parse errors block — type diagnostics are advisory. right for
    /// artifact-producing commands (`build`, `transpile`), where partially
    /// ill-typed code is still worth emitting
    ParseErrorsOnly,
    /// any error-severity diagnostic blocks. right for `run`: a program that
    /// fails `by check` must not execute — the checker's verdict and the
    /// runtime behaviour would otherwise diverge
    AllErrors,
}

/// one transpiled module, as [`check_and_transpile`] hands it over
///
/// the two texts are named rather than positional because a caller that mixes
/// them up — hashing the python as if it were the `.by`, say — would still
/// compile
pub struct Transpiled<'a> {
    pub by_path: &'a Path,
    /// the `.by` text this transpile ran on. it is the same read, not a fresh
    /// one: [`source_text()`] is memoized, so a digest taken here is over the
    /// bytes that actually produced `python`
    pub by_source: &'a str,
    /// the generated python, exactly as the caller is expected to write it out
    pub python: &'a str,
    /// generated line (0-indexed) → the `.by` line it came from
    pub line_map: &'a [Option<u32>],
    /// for each generated line, which of its columns are the author's text and where in the
    /// `.by` that text is
    pub columns: &'a [LineColumns],
    /// each function the generated python defines that the transpiler wrote or renamed, and
    /// what it stands for in the `.by`
    pub functions: &'a [GeneratedFunction],
}

/// What a run of [`check_and_transpile`] found.
///
/// `ok` and the diagnostics answer different questions, and the caller needs
/// both. The artifacts are emitted for everything that could be emitted, so a
/// file mid-edit does not take the rest of the build down; `ok` says whether
/// anything was reported, which is what a `&&` in a script reads. A command that
/// prints `error[...]` and then succeeds is one nothing can be chained onto.
pub struct Emitted {
    /// whether everything asked for was emitted and nothing was reported
    pub ok: bool,
    /// every diagnostic the check and the transpile produced, in the order they
    /// were found. the caller renders them
    pub diagnostics: Vec<Diagnostic>,
    /// whether the gate stopped the transpile before anything was emitted
    pub blocked: bool,
    /// each module that was not emitted, as it could not be read, parsed or transpiled, in the
    /// order of the handles. a gate that stops at the first failure has at most that one
    pub not_emitted: Vec<NotEmitted>,
    /// each source with an error that does not fail the command, and was emitted as a module that
    /// raises, in the order of the handles ([`Emit::answers_for`])
    pub left_out: Vec<PathBuf>,
}

/// a module [`check_and_transpile`] did not emit, as its source could not be read or parsed, or
/// its transpile failed or panicked, with what importing it raises
pub struct NotEmitted {
    pub by_path: PathBuf,
    pub file: File,
    pub uncompilable: Uncompilable,
}

/// how and where a build turns its sources into python: one value, because it
/// is one decision taken once per command and carried unchanged through the run
pub struct Emit<'a> {
    /// what the transpiler lowers for. its `runtime_module` is settled per file
    pub config: &'a Config,
    pub gate: CheckGate,
    /// the files whose errors fail the command, or `None` for every one
    ///
    /// any other file is transpiled only where nothing in it is an error: an import that was not
    /// found gives the names it binds no type, and python lowered without their types can do
    /// something else than the source says. one with an error is emitted as a module that raises when
    /// it is imported, and named in [`Emitted::left_out`], and of its diagnostics only those that
    /// say it can't be transpiled at all are reported. for [`CheckGate::ParseErrorsOnly`], as a
    /// program runs only when all of it checks
    pub answers_for: Option<&'a HashSet<File>>,
    pub rebuilder: &'a Rebuilder,
    /// what the emitted python needs that the standard library does not provide
    pub requirements: &'a mut by_transforms::RuntimeRequirements,
    /// where the runtime helpers go, and which copy each module imports. `None`
    /// pastes the definitions into every module instead
    pub runtime: Option<&'a mut RuntimeLayout>,
    /// the project's module roots, longest first, and the project root
    pub roots: &'a [PathBuf],
    pub root: &'a Path,
}

/// one module the transpile fans out over
struct Job<'a> {
    by_path: &'a Path,
    file: ruff_db::files::File,
    /// the package whose runtime copy the module imports, when the build writes
    /// one
    runtime_package: Option<RuntimePackage>,
}

/// what one module's transpile came to
enum Outcome {
    Transpiled {
        python: String,
        line_map: Vec<Option<u32>>,
        columns: Columns,
        functions: Functions,
        requirements: by_transforms::RuntimeRequirements,
    },
    /// the transpiler declined to emit the module, for whatever reason it gave
    Failed(by_transforms::TranspileError),
    /// the transpiler panicked, reported the way a check reports a panic
    Panicked(Diagnostic),
}

impl Outcome {
    fn is_failure(&self) -> bool {
        !matches!(self, Outcome::Transpiled { .. })
    }
}

/// Check every file, then for each non-blocked file call `consume` with the
/// transpiled Python.
pub fn check_and_transpile(
    db: &ProjectDatabase,
    handles: &[(PathBuf, ruff_db::files::File)],
    emit: &mut Emit<'_>,
    mut consume: impl FnMut(&Transpiled<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<Emitted> {
    let Emit {
        config,
        gate,
        answers_for,
        rebuilder,
        requirements,
        runtime,
        roots,
        root,
    } = emit;
    let gate = *gate;
    let answers_for = |file: &File| answers_for.is_none_or(|files| files.contains(file));
    let Checked {
        diagnostics: mut all_diagnostics,
        unusable,
        reported_an_error,
        mut left_out,
    } = check_all(db, handles, answers_for);
    // running a program is all-or-nothing: a module that does not check would
    // be imported by one that does. producing artifacts is not — a file mid-edit
    // must not take down the build of every unrelated module, which is exactly
    // when a code generator or a test runner is reached for
    let blocked = match gate {
        CheckGate::AllErrors => blocks_running(&all_diagnostics, &unusable),
        CheckGate::ParseErrorsOnly => false,
    };

    if blocked {
        return Ok(Emitted {
            ok: false,
            diagnostics: all_diagnostics,
            blocked: true,
            not_emitted: Vec::new(),
            left_out: Vec::new(),
        });
    }

    let mut ok = !reported_an_error && !unusable.iter().any(|(_, file, _)| answers_for(file));
    let mut not_emitted: Vec<NotEmitted> = unusable
        .iter()
        .map(|(by_path, file, diagnostics)| NotEmitted {
            by_path: by_path.clone(),
            file: *file,
            uncompilable: unusable_source(db, *file, diagnostics),
        })
        .collect();
    // the helpers a module calls come from a copy written beside it, and which
    // copy depends on where it lands, so the config is settled per file rather
    // than once for the build
    let layout = runtime.as_deref();
    let jobs: Vec<Job<'_>> = handles
        .iter()
        .filter(|(_, file)| {
            !left_out.contains(file) && !unusable.iter().any(|(_, unusable, _)| unusable == file)
        })
        .map(|(by_path, file)| Job {
            by_path,
            file: *file,
            runtime_package: layout.and_then(|layout| {
                layout.package_of(&transpiled_module_path(roots, root, by_path), by_path, db)
            }),
        })
        .collect();
    let finished: Vec<_> = fan_out(jobs, gate == CheckGate::AllErrors, db.clone(), |db, job| {
        let config = Config {
            runtime_module: job.runtime_package.as_ref().map(RuntimePackage::module),
            ..config.clone()
        };
        let rebuild = || Some(rebuilder.rebuild());
        // caught on the worker that ran it, because the hook that records a
        // panic's location and backtrace is armed per thread
        let transpiled = ty_project::catch_panic(
            &*db,
            job.file,
            PanicActivity::Transpiling,
            AssertUnwindSafe(|| {
                by_transforms::transpile_typed_with_report(&*db, job.file, &config, Some(&rebuild))
            }),
        );
        match transpiled {
            Ok(Ok(report)) => Outcome::Transpiled {
                python: report.python,
                line_map: report.line_map,
                columns: report.columns,
                functions: report.functions,
                requirements: report.requirements,
            },
            Ok(Err(error)) => Outcome::Failed(error),
            Err(panic) => Outcome::Panicked(panic),
        }
    });
    // a module holding its own helpers holds what they read of the whole program, since nothing
    // else it can read says what another module read
    let program_told: by_transforms::RuntimeRequirements = {
        let mut told = by_transforms::RuntimeRequirements::default();
        for (_, outcome) in &finished {
            if let Some(Outcome::Transpiled { requirements, .. }) = outcome {
                told.merge(requirements.clone());
            }
        }
        told
    };
    for (job, outcome) in finished {
        // a job is skipped only after an earlier one failed, and the hand-over
        // has already stopped there
        let Some(outcome) = outcome else {
            break;
        };
        if let (Some(layout), Some(package)) = (runtime.as_deref_mut(), &job.runtime_package) {
            layout.record(package);
        }
        let failure = match outcome {
            Outcome::Transpiled {
                python,
                line_map,
                columns,
                functions,
                requirements: needed,
            } => {
                requirements.merge(needed);
                let by_source = source_text(db, job.file);
                let python = if job.runtime_package.is_none() {
                    by_transforms::runtime::with_told_rows(&python, program_told.told().values())
                        .unwrap_or(python)
                } else {
                    python
                };
                consume(&Transpiled {
                    by_path: job.by_path,
                    by_source: by_source.as_str(),
                    python: &python,
                    line_map: &line_map,
                    columns: &columns,
                    functions: &functions,
                })?;
                continue;
            }
            Outcome::Failed(error) => transpile_failure_diagnostic(job.file, &error),
            Outcome::Panicked(diagnostic) => diagnostic,
        };
        not_emitted.push(NotEmitted {
            by_path: job.by_path.to_path_buf(),
            file: job.file,
            uncompilable: Uncompilable::syntax_error(db, job.file, Some(&failure)),
        });
        all_diagnostics.push(failure);
        if answers_for(&job.file) {
            ok = false;
        } else {
            left_out.insert(job.file);
        }
        if gate == CheckGate::AllErrors {
            break;
        }
    }

    // a module that could not be read or parsed is put among the handles' order with the ones
    // whose transpile failed
    let order = |file: &File| handles.iter().position(|(_, handle)| handle == file);
    not_emitted.sort_by_cached_key(|module| order(&module.file));
    let left_out: Vec<PathBuf> = handles
        .iter()
        .filter(|(_, file)| left_out.contains(file))
        .map(|(by_path, file)| {
            consume(&Transpiled {
                by_path,
                by_source: source_text(db, *file).as_str(),
                python: &left_out_module(root, by_path),
                line_map: &[],
                columns: &[],
                functions: &[],
            })?;
            Ok(by_path.clone())
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(Emitted {
        ok,
        diagnostics: all_diagnostics,
        blocked: false,
        not_emitted,
        left_out,
    })
}

/// the python of `source`, a file of the project rooted at `root` with an error the command does
/// not answer for ([`Emit::answers_for`]): importing it raises, saying what to do
///
/// it takes the place of the module so that the name is not free: what imports it would otherwise
/// find another module of the name, as the standard library's `graphlib` for a `graphlib.by`. it is
/// no `ImportError`, which a program can take for a missing optional module. a stub is read by
/// type checkers alone, and says that what it declares is not known
fn left_out_module(root: &Path, source: &Path) -> String {
    if source
        .extension()
        .is_some_and(|extension| extension == "byi")
    {
        return "from typing import Any\n\ndef __getattr__(name: str) -> Any: ...\n".to_owned();
    }
    let named = portable(source.strip_prefix(root).unwrap_or(source));
    format!(
        "raise RuntimeError({})\n",
        py_str_literal(&format!(
            "`{named}` had an error when the project was packaged, so it was not built: run `by build`"
        ))
    )
}

/// what [`check_all`] found
struct Checked {
    /// every diagnostic to report
    diagnostics: Vec<Diagnostic>,
    /// the files that cannot be transpiled at all, each with the diagnostics that say so
    unusable: Vec<Unusable>,
    /// whether a file the command answers for has an error reported
    reported_an_error: bool,
    /// the files the command does not answer for that have an error
    left_out: HashSet<File>,
}

/// checks `handles`. a diagnostic a baseline suppresses is left out, as `by check` leaves it out,
/// and so is each one in a file the command does not answer for that does not keep the file from
/// being transpiled ([`Emit::answers_for`])
fn check_all(
    db: &ProjectDatabase,
    handles: &[(PathBuf, ruff_db::files::File)],
    answers_for: impl Fn(&File) -> bool,
) -> Checked {
    // the same fan-out `by check` uses. two separate wins, and it took measuring
    // several variants to tell them apart: the fan-out is worth about half the
    // wall time, and the rest — a 10x drop in *total* cpu — comes from
    // `map_with_db` handing each rayon job its own `Db` clone. a serial loop that
    // only recreates the handle per file gets that second win too (37.5s wall /
    // 16.6s cpu, against this version's 17.8s / 23.1s), so the saving is the fresh
    // handle rather than the parallelism.
    //
    // *why* a fresh handle is cheaper is not established. a salsa clone shares its
    // memo tables, so the only per-handle state is `ZalsaLocal`; the cost that
    // disappears is real re-inference rather than bookkeeping, and one file in the
    // project accounts for nearly all of it. what is ruled out: this is not a
    // general tax on holding a handle. `by check` over the same project on a single
    // serial handle is 9.7s of cpu for every file, with no sign of the effect, so
    // whatever this is belongs to what a *build* does — checking and transpiling
    // through the same handle while type-aware passes build databases of their own.
    //
    // deliberately without `with_min_len`, which the neighbouring `map_with_db`
    // callers use to cut database-cloning overhead: here the cloning *is* the win.
    // batching files into fewer jobs measured 4.5x slower, and cloning only every
    // 32 files gives the saving up entirely — so anything that reduces the number
    // of clones silently undoes this
    //
    // ignoring the check mode, because these files are what the output is made of:
    // a language server whose mode reports diagnostics only for open files still
    // has to refuse a closed one that does not check, before its bytes are written
    // into a tree a program is running out of
    let checked: Vec<Vec<Diagnostic>> = handles
        .par_iter()
        .map_with_db(db, |db, (_, file)| {
            ty_project::check_file_ignoring_check_mode(db, *file)
        })
        .collect();
    let mut all_diagnostics: Vec<Diagnostic> = Vec::new();
    let mut unusable: Vec<Unusable> = Vec::new();
    let mut reported_an_error = false;
    let mut left_out = HashSet::default();
    for ((by_path, file), mut diags) in handles.iter().zip(checked) {
        let unusable_source: Vec<Diagnostic> = diags
            .iter()
            .filter(|d| is_unusable_source(d))
            .cloned()
            .collect();
        if !unusable_source.is_empty() {
            unusable.push((by_path.clone(), *file, unusable_source));
        }
        retain_visible_diagnostics(&mut diags);
        let has_an_error = diags.iter().any(|d| d.severity() >= Severity::Error);
        if answers_for(file) {
            reported_an_error |= has_an_error;
        } else {
            if has_an_error {
                left_out.insert(*file);
            }
            diags.retain(is_unusable_source);
        }
        all_diagnostics.extend(diags);
    }
    Checked {
        diagnostics: all_diagnostics,
        unusable,
        reported_an_error,
        left_out,
    }
}

/// a file that cannot be transpiled at all, with the diagnostics that say why
type Unusable = (PathBuf, File, Vec<Diagnostic>);

/// whether what a check reported keeps a program from running: an error, or a file that cannot
/// be transpiled
fn blocks_running(diagnostics: &[Diagnostic], unusable: &[Unusable]) -> bool {
    !unusable.is_empty() || diagnostics.iter().any(|d| d.severity() >= Severity::Error)
}

/// what keeps `by run` from running a program made of `handles`, checked as
/// [`check_and_transpile`] checks them under [`CheckGate::AllErrors`]: every diagnostic of a
/// program that does not check, and nothing of one that does
///
/// a module put into a program that is running already is that program continuing, so it is let
/// in only when the whole program, as it is with the module, would run
pub(crate) fn check_running(
    db: &ProjectDatabase,
    handles: &[(PathBuf, ruff_db::files::File)],
) -> Vec<Diagnostic> {
    let Checked {
        diagnostics,
        unusable,
        ..
    } = check_all(db, handles, |_| true);
    if blocks_running(&diagnostics, &unusable) {
        diagnostics
    } else {
        Vec::new()
    }
}

/// Run `transpile` over every job in parallel, and hand each job back with what
/// it came to, in the jobs' own order whatever order they finished in.
///
/// With `stop_at_first_failure`, a job is not started once a job before it has
/// failed: the caller stops at the first failure in order, so nothing after it is
/// needed. It comes back with no outcome.
///
/// Each job gets its own copy of `handle`, as the check's jobs each get their own
/// handle on the project db, and none is attached for the whole job: a type-aware
/// pass analyses rewritten source in databases of its own, and salsa refuses to
/// attach a second database on a thread that already has one attached. That holds
/// only because a rayon worker has nothing attached between jobs, so a rayon job
/// that runs attached must never block on nested parallelism, where its worker
/// could steal one of these jobs and run it under that attachment.
fn fan_out<J, H>(
    jobs: Vec<J>,
    stop_at_first_failure: bool,
    handle: H,
    transpile: impl Fn(&mut H, &J) -> Outcome + Sync + Send,
) -> Vec<(J, Option<Outcome>)>
where
    J: Send,
    H: Clone + Send,
{
    let first_failure = AtomicUsize::new(usize::MAX);
    jobs.into_par_iter()
        .enumerate()
        .map_with(handle, |handle, (index, job)| {
            if index > first_failure.load(Ordering::Relaxed) {
                return (job, None);
            }
            let outcome = transpile(handle, &job);
            if stop_at_first_failure && outcome.is_failure() {
                first_failure.fetch_min(index, Ordering::Relaxed);
            }
            (job, Some(outcome))
        })
        .collect()
}

/// Whether this diagnostic says the file has no source to transpile: it could
/// not be parsed, or it could not be read at all (an encoding ty does not speak,
/// a permission error). Either way the transpiler sees an empty module, so
/// emitting for it would write an empty file over the real one.
pub fn is_unusable_source(d: &Diagnostic) -> bool {
    matches!(d.id(), DiagnosticId::InvalidSyntax | DiagnosticId::Io)
        && d.severity() >= Severity::Error
}

/// what the project asks a transpile of one of its modules to be: lowered for the python version
/// it targets
pub fn project_config(db: &ProjectDatabase) -> Config {
    Config {
        min_version: db
            .project()
            .program(db)
            .python_version(db)
            .to_string()
            .parse()
            .unwrap_or_else(|_| Config::default().min_version),
        float_literals: float_literal_lowering(
            db.project().metadata(db).to_merged_options().options(),
        ),
        lazy_imports: lazy_imports(db.project().metadata(db).to_merged_options().options()),
        ..Config::default()
    }
}

/// whether a project configured with `options` defers an import written neither `lazy` nor
/// `eager`
pub fn lazy_imports(options: &Options) -> bool {
    options
        .lowering
        .as_ref()
        .and_then(|lowering| lowering.lazy_imports.as_deref().copied())
        .unwrap_or(true)
}

/// the runtime soundness checks a build of a project configured with `options` holds, where the
/// command gives no `--soundness`
pub fn build_soundness(options: &Options) -> SoundnessPositions {
    let configured = options
        .build
        .as_ref()
        .and_then(|build| build.soundness.as_deref());
    let listed = match configured {
        Some(BuildSoundness::Set(SoundnessSet::Default)) | None => {
            return SoundnessPositions::defaults();
        }
        Some(BuildSoundness::Set(SoundnessSet::All)) => return SoundnessPositions::all(),
        Some(BuildSoundness::Set(SoundnessSet::None)) => return SoundnessPositions::none(),
        Some(BuildSoundness::Positions(listed)) => listed,
    };
    let mut positions = SoundnessPositions::none();
    for position in listed {
        let on = match position {
            SoundnessPosition::GenericCalls => &mut positions.generic_calls,
            SoundnessPosition::Projections => &mut positions.projections,
            SoundnessPosition::Iterations => &mut positions.iterations,
            SoundnessPosition::Assignments => &mut positions.assignments,
            SoundnessPosition::Returns => &mut positions.returns,
            SoundnessPosition::Arguments => &mut positions.arguments,
            SoundnessPosition::Parameters => &mut positions.parameters,
        };
        *on = true;
    }
    positions
}

/// how a project configured with `options` spells a float or complex literal type in the python
/// it emits
pub fn float_literal_lowering(options: &Options) -> by_transforms::FloatLiteralLowering {
    match options
        .lowering
        .as_ref()
        .and_then(|lowering| lowering.float_literals.as_deref())
    {
        Some(FloatLiteralLowering::Literal) => by_transforms::FloatLiteralLowering::Literal,
        Some(FloatLiteralLowering::Nominal) | None => by_transforms::FloatLiteralLowering::Nominal,
    }
}

/// `checked`, what checking the project found, with each binding that takes over the name of a
/// runtime helper its module's lowering writes, which `by build` and `by run` would refuse
///
/// whether the lowering writes the helper is what lowering the module finds out, and only the
/// transpiler's own check can't drift from what it refuses, so a module that binds such a name
/// is lowered to ask. few do, and a module the check found an error in is not asked: its transpile
/// fails as often as not on what the check reported
pub fn with_helper_name_clashes(
    db: &ProjectDatabase,
    mut checked: Vec<Diagnostic>,
) -> Vec<Diagnostic> {
    let has_error: HashSet<File> = checked
        .iter()
        .filter(|diagnostic| diagnostic.severity() >= Severity::Error)
        .filter_map(|diagnostic| Some(diagnostic.primary_span()?.expect_ty_file()))
        .collect();
    let config = Config {
        stamps_undetermined: true,
        ..project_config(db)
    };
    let clashes: Vec<Diagnostic> = db
        .project()
        .files(db)
        .into_iter()
        .filter(|file| file.source_type(db).is_basedpython() && !has_error.contains(file))
        .filter(|file| {
            let python_file = db.program_file(*file).python_file(db);
            by_transforms::binds_a_helper_name(parsed_module(db, python_file).load(db).suite())
        })
        .filter_map(|file| {
            let transpiled = ty_project::catch_panic(
                db,
                file,
                PanicActivity::Transpiling,
                AssertUnwindSafe(|| by_transforms::transpile_typed(db, file, &config, None)),
            );
            // any other failure, and a panic, is for the command that would have been stopped by
            // it to report, as it always has been
            match transpiled {
                Ok(Err(error))
                    if error.kind == by_transforms::TranspileErrorKind::HelperNameClash =>
                {
                    Some(transpile_failure_diagnostic(file, &error))
                }
                _ => None,
            }
        })
        .collect();
    if !clashes.is_empty() {
        checked.extend(clashes);
        checked.sort_by(|left, right| {
            left.rendering_sort_key(db)
                .cmp(&right.rendering_sort_key(db))
        });
    }
    checked
}

/// a module of the program that could not be transpiled, which a program run in place has no
/// transpile of: importing it raises the exception python raises for a module it cannot compile,
/// at this place in its source, 1-based lines and columns as python counts them. a source that
/// does not parse raises the parser's error, and one whose transpile `by` refused a
/// `SyntaxError`, worded as `by` words why, as python raises one for code its compiler refuses
/// after it has parsed it
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Uncompilable {
    /// the digest of the source this describes, which a source saved since no longer has. `None`
    /// for a source that could not be read, which raises what reading it raises, while it cannot
    digest: Option<String>,
    /// the name of python's exception, `SyntaxError`, `IndentationError` or `TabError`, or `OSError`
    /// for a source that could not be read
    class: String,
    /// the error as the parser or `by` words it
    message: String,
    /// where it is, `None` for an error python names no place of
    line: Option<usize>,
    column: Option<usize>,
    end_line: Option<usize>,
    end_column: Option<usize>,
}

impl Uncompilable {
    /// a `SyntaxError` for the module at `file`, which `by` could not transpile for `failure`,
    /// worded as it is and at the place it names, if it names one
    fn syntax_error(db: &ProjectDatabase, file: File, failure: Option<&Diagnostic>) -> Self {
        let source = source_text(db, file);
        Self::raised_at(
            db,
            file,
            Some(crate::sourcemap::content_digest(source.as_bytes())),
            "SyntaxError".to_owned(),
            failure.map_or_else(String::new, |failure| failure.concise_message().to_string()),
            failure
                .and_then(Diagnostic::primary_span_ref)
                .and_then(Span::range),
        )
    }

    fn raised_at(
        db: &ProjectDatabase,
        file: File,
        digest: Option<String>,
        class: String,
        message: String,
        range: Option<TextRange>,
    ) -> Self {
        let source = source_text(db, file);
        let lines = ruff_db::source::line_index(db, file);
        let start = range.map(|range| lines.line_column(range.start(), source.as_str()));
        let end = range.map(|range| lines.line_column(range.end(), source.as_str()));
        Self {
            digest,
            class,
            message,
            line: start.map(|start| start.line.get()),
            column: start.map(|start| start.column.get()),
            end_line: end.map(|end| end.line.get()),
            end_column: end.map(|end| end.column.get()),
        }
    }
}

/// what importing the module at `file` raises, whose source `diagnostics` say cannot be
/// transpiled: the error of a source that does not parse, the error reading it of one that cannot
/// be read, and otherwise a `SyntaxError` worded as the first of `diagnostics`, where it is
fn unusable_source(db: &ProjectDatabase, file: File, diagnostics: &[Diagnostic]) -> Uncompilable {
    if let Some(unparsed) = unparsed(db, file) {
        return unparsed;
    }
    if source_text(db, file).read_error().is_some() {
        let message = diagnostics
            .first()
            .map(|diagnostic| diagnostic.concise_message().to_string())
            .unwrap_or_default();
        return Uncompilable::raised_at(db, file, None, "OSError".to_owned(), message, None);
    }
    Uncompilable::syntax_error(db, file, diagnostics.first())
}

/// what makes the module at `file` [`Uncompilable`] for its source, or `None` for one whose source
/// parses: a syntax error for the python it targets, or a source that is not utf-8, which is what
/// the checker reads a `.by` as, a coding declaration or none
pub(crate) fn unparsed(db: &ProjectDatabase, file: File) -> Option<Uncompilable> {
    let source = source_text(db, file);
    if source.read_error().is_some() {
        return undecodable(db, file);
    }
    let error = by_transforms::first_source_syntax_error(db, file)?;
    Some(Uncompilable::raised_at(
        db,
        file,
        Some(crate::sourcemap::content_digest(source.as_bytes())),
        error.class.name().to_owned(),
        error.message,
        error.range,
    ))
}

/// the [`Uncompilable`] of a `.by` that is not utf-8, which python raises a `SyntaxError` for, at its
/// first byte that is no part of a utf-8 character, worded as python's codec words why, or `None`
/// for one that cannot be read at all
fn undecodable(db: &ProjectDatabase, file: File) -> Option<Uncompilable> {
    let bytes = std::fs::read(file.path(db).as_system_path()?.as_std_path()).ok()?;
    let error = std::str::from_utf8(&bytes).err()?;
    let at = error.valid_up_to();
    let byte = bytes[at];
    let reason = match error.error_len() {
        None => "unexpected end of data",
        Some(_) if (0x80..=0xc1).contains(&byte) || byte >= 0xf5 => "invalid start byte",
        Some(_) => "invalid continuation byte",
    };
    let line_start = memchr::memrchr(b'\n', &bytes[..at]).map_or(0, |newline| newline + 1);
    let line = memchr::memchr_iter(b'\n', &bytes[..at]).count() + 1;
    let column = at - line_start + 1;
    Some(Uncompilable {
        digest: Some(crate::sourcemap::content_digest(&bytes)),
        class: "SyntaxError".to_owned(),
        message: format!(
            "(unicode error) 'utf-8' codec can't decode byte 0x{byte:02x} in position {at}: \
             {reason}"
        ),
        line: Some(line),
        column: Some(column),
        end_line: Some(line),
        end_column: Some(column),
    })
}

/// Build a diagnostic for a transpile failure, annotated against the `.by`
/// source. When the failure maps back to a `.by` range, attach it so the
/// diagnostic renders with `--> file:line:col` and a source caret like any
/// other; otherwise fall back to a bare message.
///
/// The id is the failure's own kind, because they read differently to whoever gets them: a
/// source that does not parse is `invalid-syntax` as `by check` reports it, and a refusal is
/// about the module and says what to rename, while the transpiler's own `invalid-syntax` and
/// `internal-error` are about the transpiler and the next step is to report them.
pub fn transpile_failure_diagnostic(
    file: ruff_db::files::File,
    err: &by_transforms::TranspileError,
) -> Diagnostic {
    let id = match err.kind {
        by_transforms::TranspileErrorKind::SourceSyntax
        | by_transforms::TranspileErrorKind::InvalidSyntax => DiagnosticId::InvalidSyntax,
        by_transforms::TranspileErrorKind::Refused
        | by_transforms::TranspileErrorKind::HelperNameClash => DiagnosticId::TranspileRefused,
        by_transforms::TranspileErrorKind::Bug => DiagnosticId::InternalError,
    };
    let mut diag = Diagnostic::new(id, Severity::Error, err.message.clone());
    if let Some(range) = err.by_range {
        diag.annotate(Annotation::primary(Span::from(file).with_range(range)));
    }
    diag
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use ruff_db::diagnostic::{Diagnostic, DiagnosticId, Severity};

    use super::{Outcome, fan_out};

    fn transpiled() -> Outcome {
        Outcome::Transpiled {
            python: String::new(),
            line_map: Vec::new(),
            columns: Vec::new(),
            functions: Vec::new(),
            requirements: by_transforms::RuntimeRequirements::default(),
        }
    }

    fn panicked() -> Outcome {
        Outcome::Panicked(Diagnostic::new(
            DiagnosticId::Panic,
            Severity::Fatal,
            "the transpiler is broken",
        ))
    }

    fn pool(threads: usize) -> rayon::ThreadPool {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .expect("a thread pool")
    }

    /// the first job cannot finish until the second has, so the order they finish in is the
    /// reverse of theirs, and the jobs still come back in their own
    #[test]
    fn jobs_come_back_in_their_own_order_whatever_order_they_finish_in() {
        let (second_finished, wait_for_second) = mpsc::channel::<()>();
        let wait_for_second = Mutex::new(wait_for_second);
        let second_finished = Mutex::new(second_finished);
        let saw_the_second_finish = AtomicUsize::new(0);

        let finished = pool(2).install(|| {
            fan_out(vec![0, 1], false, (), |(), job: &usize| {
                if *job == 0 {
                    let waited = wait_for_second
                        .lock()
                        .expect("the receiver")
                        .recv_timeout(Duration::from_secs(30));
                    if waited.is_ok() {
                        saw_the_second_finish.fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    let _ = second_finished.lock().expect("the sender").send(());
                }
                transpiled()
            })
        });

        assert_eq!(
            saw_the_second_finish.load(Ordering::Relaxed),
            1,
            "the two jobs did not run at the same time"
        );
        let order: Vec<usize> = finished.iter().map(|(job, _)| *job).collect();
        assert_eq!(order, [0, 1]);
        assert!(finished.iter().all(|(_, outcome)| outcome.is_some()));
    }

    /// one thread runs the jobs in their order, so every job after the failed first one is
    /// one that had not started when it failed
    #[test]
    fn a_job_after_a_failure_is_not_started_when_the_caller_stops_there() {
        let started = AtomicUsize::new(0);
        let finished = pool(1).install(|| {
            fan_out(vec![0, 1, 2, 3], true, (), |(), job: &usize| {
                started.fetch_add(1, Ordering::Relaxed);
                if *job == 0 { panicked() } else { transpiled() }
            })
        });

        assert_eq!(started.load(Ordering::Relaxed), 1);
        let ran: Vec<bool> = finished
            .iter()
            .map(|(_, outcome)| outcome.is_some())
            .collect();
        assert_eq!(ran, [true, false, false, false]);
    }

    /// a build reports every module it could not emit, so a failure stops nothing there
    #[test]
    fn every_job_runs_when_the_caller_goes_on_past_a_failure() {
        let finished = pool(1).install(|| {
            fan_out(vec![0, 1, 2], false, (), |(), job: &usize| {
                if *job == 0 { panicked() } else { transpiled() }
            })
        });

        assert!(finished.iter().all(|(_, outcome)| outcome.is_some()));
    }
}
