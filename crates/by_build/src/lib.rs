//! the native build driver
//!
//! takes verified BIR, emits C, writes the runtime header beside it, and invokes
//! the platform C compiler to produce a loadable extension module.

pub mod toolchain;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use by_ir::function::ModuleIr;
use by_ir::verify::verify_module;
use sha2::{Digest, Sha256};

pub use toolchain::Toolchain;

pub(crate) mod annotate;

/// what a build produced
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// the generated C, kept for `--annotate` and for debugging
    pub source: PathBuf,
    /// the header every generated `.c` includes, at the root of the tree
    pub header: PathBuf,
    /// the loadable extension, or `None` when only the C was emitted
    ///
    /// a caller that records what the build wrote — so that a later one can take
    /// a stale file back — has to be told the difference. naming the extension an
    /// `--emit-c-only` run *would* have built is not harmless: the name is
    /// `<module>.so`, which is not where any real build puts it (that is
    /// `Toolchain::extension_path`, tagged with the interpreter's abi), so a
    /// caller checking the file system for it finds nothing, records nothing, and
    /// prunes the extension a previous real build left
    pub extension: Option<PathBuf>,
    /// the `--annotate` report, when one was asked for
    pub annotation: Option<PathBuf>,
    /// what the extension was compiled from, kept beside it so that a later build can tell
    /// whether the extension is the one it would compile, or `None` when only the C was
    /// emitted
    pub record: Option<PathBuf>,
}

/// lower `.by` source and compile it to a native extension in `out_dir`
///
/// the whole pipeline in one call: parse and check, lower to BIR, verify, emit
/// C, and invoke the platform compiler
pub fn build_source(
    source: &str,
    module_name: impl Into<by_ir::ModuleName>,
    toolchain: &Toolchain,
    out_dir: &Path,
    options: &Options,
) -> Result<Built> {
    let module = lower(source, module_name, options, Some(toolchain))?;
    let mut artifact = build_module(&module, toolchain, out_dir)?;
    artifact.annotation = write_annotation(&module, out_dir, options)?;
    Ok(Built {
        artifact,
        declined: left_interpreted(&module),
    })
}

/// compile a module the caller lowered itself
///
/// `by compile` uses this: a whole-project build lowers every file against one
/// project database, so cross-module types resolve. lowering per file instead
/// makes an imported class gradual, which is sound — it degrades to the object
/// protocol — but reports `--no-any` failures that are pure noise
pub fn build_lowered(
    module: ModuleIr,
    source: &str,
    toolchain: &Toolchain,
    out_dir: &Path,
    options: &Options,
) -> Result<Built> {
    let module = finish(module, source, options, Some(toolchain))?;
    let mut artifact = build_module(&module, toolchain, out_dir)?;
    artifact.annotation = write_annotation(&module, out_dir, options)?;
    Ok(Built {
        artifact,
        declined: left_interpreted(&module),
    })
}

/// as [`build_lowered`], but writing only the generated C
///
/// the toolchain is still wanted, and for the same reason a real build wants it: it
/// is the interpreted twin's compiled form that a caller passing `None` gives up,
/// and the C then written is not the C a build would have written
pub fn emit_lowered(
    module: ModuleIr,
    source: &str,
    toolchain: Option<&Toolchain>,
    out_dir: &Path,
    options: &Options,
) -> Result<Built> {
    let module = finish(module, source, options, toolchain)?;
    emit_verified(&module, out_dir, options)
}

/// lower `.by` source and write the generated C, without invoking a compiler
///
/// the extension path in the returned [`Artifact`] is where the extension *would*
/// be written, so `--emit-c-only` and a real build report the same layout
pub fn emit_source(
    source: &str,
    module_name: impl Into<by_ir::ModuleName>,
    toolchain: Option<&Toolchain>,
    out_dir: &Path,
    options: &Options,
) -> Result<Built> {
    let module = lower(source, module_name, options, toolchain)?;
    emit_verified(&module, out_dir, options)
}

/// verify a lowered module and write its C
fn emit_verified(module: &ModuleIr, out_dir: &Path, options: &Options) -> Result<Built> {
    verify(module)?;
    fs::create_dir_all(out_dir)
        .with_context(|| format!("could not create {}", out_dir.display()))?;
    let header = out_dir.join(by_rt::BY_H_NAME);
    fs::write(&header, by_rt::BY_H)?;

    let source_path = out_dir.join(module.name.relative_path(".c"));
    create_parent(&source_path)?;
    fs::write(&source_path, by_codegen_c::emit_module(module))
        .with_context(|| format!("could not write {}", source_path.display()))?;

    Ok(Built {
        artifact: Artifact {
            source: source_path,
            header,
            extension: None,
            annotation: write_annotation(module, out_dir, options)?,
            record: None,
        },
        declined: left_interpreted(module),
    })
}

/// make the directory `path` is to be written into
///
/// an artefact sits at its module's own place in the output tree, so a package
/// member's directory may not exist yet
fn create_parent(path: &Path) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))
}

/// what a build is allowed to leave interpreted
///
/// [`Default`] is written out rather than derived because one of these is on by
/// default: a derived `false` for [`Self::verify_install`] would take the check out of
/// every build that did not name it, which is every build in the workspace
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one independent `by compile` switch, and grouping them would only \
              put a name between the flag and the field it sets"
)]
pub struct Options {
    /// reject a compiled function that has a gradual type.
    ///
    /// this buys no speed on its own — it is a *predictability* contract. a
    /// gradual type still compiles, through python's object protocol, so it
    /// costs speed with nothing to say so, and a module that means to be fully
    /// typed should be able to say so and be held to it
    pub no_any: bool,
    /// reject *any* decline, whatever the reason.
    ///
    /// stricter than [`Self::no_any`], and a different question: `no_any` asks
    /// "is this module fully typed", this asks "does this module compile
    /// entirely", which also fails on a type the compiler simply does not
    /// represent yet
    pub require_native: bool,
    /// write an `annotate` report next to the generated C.
    ///
    /// a decline is invisible unless you look, and the printed count says how many
    /// without saying which
    pub annotate: bool,
    /// which language the source is written in
    ///
    /// it decides where a declined function's interpreted definition comes from.
    /// a `.by` source has to be transpiled before anything can run from it; a `.py`
    /// source *is* the thing that runs, and transpiling one anyway would be a round
    /// trip through a different program — the transpiler inserts soundness checks
    /// and sentinels of its own — so it is used verbatim
    pub language: by_irbuild::Language,
    /// have each licensed direct call re-ask, at runtime, the lookup it skips, and
    /// abort where the two disagree.
    ///
    /// a *licence* is the compiler's decision that a call may go straight to a
    /// compiled body because nothing can have put something else under the name. it
    /// is a claim nothing checks, and one that is wrong is a wrong answer with
    /// nothing to report it. this is that claim asked out loud, at every call it was
    /// taken at — which costs the lookup the licence exists to avoid, so it is a
    /// mode rather than the default
    pub recheck_licences: bool,
    /// the transpiler configuration for the interpreted fallback, when there is
    /// one to transpile
    ///
    /// `None` means the default. it matters because a declined function *runs*
    /// from this source, so a build that means to insert extra soundness checks
    /// has to insert them here too or the two halves of the module disagree
    pub fallback: Option<by_transforms::Config>,
    /// have module init end by checking that every class it reported as compiled is
    /// the class standing under its own name when the import returns.
    ///
    /// on by default. a class that quietly leaves its interpreted definition standing
    /// answers exactly as the twin does, so it agrees with every differential rung at
    /// once while `--annotate` goes on reporting it compiled — which is how a coverage
    /// figure becomes an upper bound without anyone noticing. the check runs once per
    /// module at import rather than per call
    pub verify_install: bool,
    /// count compiled calls against python's recursion limit, as well as against the
    /// stack.
    ///
    /// on by default, so a compiled recursion raises `RecursionError` at the depth the
    /// interpreted one does. off, a recursion is stopped only where the stack would run
    /// out, which saves the count on every call inside a cycle of compiled calls and
    /// leaves `sys.setrecursionlimit` unobserved by them. neither setting can crash
    pub follow_recursion_limit: bool,
    /// have a compiled call to a function the module defines go straight to its native
    /// entry, without asking whether the name still holds that function.
    ///
    /// off by default, so a module function rebound, deleted or patched from outside —
    /// `mock.patch("mod.fn")` — or given another `__code__` or other defaults reaches the
    /// module's own compiled callers as it reaches python's. on, they go on calling the
    /// function the module was compiled with, which saves the question on every such call
    pub bind_functions_early: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            no_any: false,
            require_native: false,
            annotate: false,
            language: by_irbuild::Language::default(),
            fallback: None,
            recheck_licences: false,
            verify_install: true,
            follow_recursion_limit: true,
            bind_functions_early: false,
        }
    }
}

impl Options {
    /// what these options ask the lowering itself for
    pub fn lowering(&self) -> by_irbuild::LowerOptions {
        by_irbuild::LowerOptions {
            language: self.language,
            fallback: self.fallback.clone().unwrap_or_default(),
            recheck_licences: self.recheck_licences,
            bind_functions_early: self.bind_functions_early,
        }
    }
}

/// write the `--annotate` report, when one was asked for
fn write_annotation(
    module: &ModuleIr,
    out_dir: &Path,
    options: &Options,
) -> Result<Option<PathBuf>> {
    if !options.annotate {
        return Ok(None);
    }
    let path = out_dir.join(module.name.relative_path(".annotated"));
    create_parent(&path)?;
    fs::write(&path, annotate::report(module))
        .with_context(|| format!("could not write {}", path.display()))?;
    Ok(Some(path))
}

/// every function an import of `module` runs from its interpreted definition: each one
/// that declined, and each one that compiled and is never installed — see
/// [`ModuleIr::unreached`](by_ir::function::ModuleIr::unreached)
fn left_interpreted(module: &by_ir::function::ModuleIr) -> Vec<by_ir::function::Declined> {
    module
        .declined
        .iter()
        .cloned()
        .chain(
            module
                .unreached()
                .into_iter()
                .map(|unreached| by_ir::function::Declined {
                    name: unreached.name,
                    reason: unreached.reason,
                    range: unreached.range,
                }),
        )
        .collect()
}

fn render_declines<'a>(declines: impl Iterator<Item = &'a by_ir::function::Declined>) -> String {
    declines
        .map(|declined| format!("  {}: {}", declined.name, declined.reason))
        .collect::<Vec<_>>()
        .join("\n")
}

/// lower `.by` source on its own, analysed at the version of the interpreter `toolchain`
/// builds for, which is the version its interpreted fallback is transpiled for
fn lower_source(
    source: &str,
    module_name: impl Into<by_ir::ModuleName>,
    options: &Options,
    toolchain: Option<&Toolchain>,
) -> by_ir::function::ModuleIr {
    by_irbuild::module_from_source_at(
        source,
        module_name,
        options.lowering(),
        analysis_version(options, toolchain),
    )
}

/// the version a module built for the interpreter `toolchain` builds for is analysed at, the
/// version its interpreted fallback is transpiled for — see `fallback_config`. a caller that
/// lowers against a database of its own builds that database at this version
pub fn analysis_version(
    options: &Options,
    toolchain: Option<&Toolchain>,
) -> by_transforms::PythonVersion {
    fallback_config(options, toolchain).min_version
}

/// lower `.by` source, attaching the transpiled python that supplies the
/// module's interpreted definitions
fn lower(
    source: &str,
    module_name: impl Into<by_ir::ModuleName>,
    options: &Options,
    toolchain: Option<&Toolchain>,
) -> Result<by_ir::function::ModuleIr> {
    finish(
        lower_source(source, module_name, options, toolchain),
        source,
        options,
        toolchain,
    )
}

/// the config the interpreted fallback is transpiled with, and the version both halves of
/// the module are analysed at
///
/// the version has to be the *interpreter's*, because the fallback runs inside the
/// extension at import time — emitting syntax the interpreter cannot parse makes the whole
/// module fail to load, taking every function with it. the compiled half is analysed at
/// the same one: a `sys.version_info` test settles which branch binds a name, and analysed
/// at a newer python the module laid a value out as the branch the interpreter never takes
/// binds it, then refused the value the interpreter's own branch bound
fn fallback_config(options: &Options, toolchain: Option<&Toolchain>) -> by_transforms::Config {
    let mut config = options.fallback.clone().unwrap_or_default();
    if let Some((major, minor)) = toolchain.and_then(|toolchain| toolchain.version)
        && let Ok(parsed) = format!("{major}.{minor}").parse()
    {
        config.min_version = parsed;
    }
    config
}

/// apply the gates, optimize, and attach the interpreted fallback
///
/// split out from [`lower`] because a whole-project build lowers against a real
/// project database — one the caller owns — and only this half is shared
fn finish(
    mut module: by_ir::function::ModuleIr,
    source: &str,
    options: &Options,
    toolchain: Option<&Toolchain>,
) -> Result<by_ir::function::ModuleIr> {
    // the generated C points back at the `.by` it came from, so a compiler warning
    // or a debugger lands on source somebody wrote. a caller that knows the real
    // path sets this itself — the bare module name is the fallback
    if module.lines.is_none() {
        let path = module
            .name
            .relative_path(&format!(".{}", options.language.extension()));
        module.lines = Some(by_ir::function::LineTable::new(
            path.display().to_string(),
            source,
        ));
    }

    module.verify_install = options.verify_install;
    module.follow_recursion_limit = options.follow_recursion_limit;

    if options.require_native {
        let left = left_interpreted(&module);
        if !left.is_empty() {
            bail!(
                "`require-native` is on and {} function(s) were left interpreted:\n{}",
                left.len(),
                render_declines(left.iter())
            );
        }
    }
    if options.no_any && !module.gradual.is_empty() {
        let places = module
            .gradual
            .iter()
            .map(|use_| format!("  {}: `{}` is gradual", use_.function, use_.place))
            .collect::<Vec<_>>()
            .join("\n");
        bail!(
            "`no-any` is on and {} place(s) in this module have a gradual type:\n{places}",
            module.gradual.len()
        );
    }

    by_opt::optimize(&mut module).map_err(|(pass, errors)| {
        let detail = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n  ");
        anyhow::anyhow!("the `{pass}` pass produced ill-formed IR:\n  {detail}")
    })?;

    let twin = interpreted_source(&mut module, source, options)?;
    // a decorator module init applies to the native definition would otherwise run here
    // too, over the twin's — once for each definition rather than once for the name
    let twin = by_irbuild::without_init_decorators(&twin, &module)
        .map_err(|error| anyhow::anyhow!("could not prepare the interpreted fallback: {error}"))?;
    // and a class init reads against what its statement bound has that statement record it
    let twin = by_irbuild::with_bound_records(&twin, &module)
        .map_err(|error| anyhow::anyhow!("could not prepare the interpreted fallback: {error}"))?;
    // a nested function's annotations are the twin's, evaluated by python, so they are
    // written from the twin's text
    by_irbuild::annotations::write_factories(&mut module, &twin);
    // and the same program compiled, so that importing the artefact does not have to
    // parse it all over again. it is asked for after every rewrite above, because what
    // gets compiled has to be exactly what would otherwise be run
    // a compiled module publishes a real `function` under each of its own function
    // names rather than the native object, because a `PyCFunction` is not a
    // descriptor and so never receives a receiver when it is installed on a class.
    // the forwarders are python, and this is where python gets compiled — so they
    // are written into the twin before it is handed to the interpreter
    let twin = match by_irbuild::shims::shims(&module, &twin) {
        Some(shims) => {
            module.shims = Some(shims.install);
            format!("{twin}{}", shims.source)
        }
        None => twin,
    };
    module.fallback_code = toolchain.and_then(|toolchain| toolchain.marshal(&twin));
    module.fallback_source = Some(twin);
    Ok(module)
}

/// the python the module's interpreted definitions come from
///
/// a `.py` source is already what runs. a `.by` one is transpiled where it is lowered, out of the
/// database it is lowered from, so that it is the python the interpreted build has for it
fn interpreted_source(module: &mut ModuleIr, source: &str, options: &Options) -> Result<String> {
    if options.language == by_irbuild::Language::Python {
        return Ok(source.to_string());
    }
    if let Some(untranspiled) = module.untranspiled.take() {
        let at = match (untranspiled.range, &module.lines) {
            (Some((start, _)), Some(lines)) => {
                format!("{}:{}: ", lines.path, lines.line(start))
            }
            _ => String::new(),
        };
        bail!(
            "could not transpile for the interpreted fallback: {at}{}",
            untranspiled.message
        );
    }
    module
        .fallback_source
        .take()
        .context("the module was lowered without the python of its interpreted definitions")
}

/// a build, plus what it could not lower natively
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub artifact: Artifact,
    /// each function left to the interpreted definition
    pub declined: Vec<by_ir::function::Declined>,
}

/// a module the caller lowered, finished and verified, with the C it compiles from, before the
/// compiler runs
///
/// the C is a faithful function of the optimized BIR, so what [`Self::identity`] holds is
/// everything an extension built from it is a function of: a caller that keeps extensions can
/// tell from it whether one it has is this one, without running the compiler
pub struct Prepared {
    module: ModuleIr,
    c: String,
}

/// finish a module the caller lowered itself and emit its C, as [`build_lowered`] does before
/// it compiles
pub fn prepare_lowered(
    module: ModuleIr,
    source: &str,
    toolchain: &Toolchain,
    options: &Options,
) -> Result<Prepared> {
    let module = finish(module, source, options, Some(toolchain))?;
    verify(&module)?;
    let c = by_codegen_c::emit_module(&module);
    Ok(Prepared { module, c })
}

impl Prepared {
    /// what the extension built from this with `toolchain` is a function of: the runtime
    /// header, the C, the compiler's command, in which the paths a build writes stand for
    /// themselves relative to its output tree, and the compiler that command runs
    pub fn identity(&self, toolchain: &Toolchain) -> Vec<u8> {
        identity(&self.module.name, &self.c, by_rt::BY_H, toolchain)
    }

    /// compile it to a native extension in `out_dir`, as [`build_module`] compiles a module
    pub fn build(&self, toolchain: &Toolchain, out_dir: &Path) -> Result<Artifact> {
        compile_emitted(&self.module.name, &self.c, by_rt::BY_H, toolchain, out_dir)
    }
}

/// refuse a module that is not well-formed, or that python could not load the extension of
///
/// codegen is only correct for verified BIR, so skipping the check would trade a clear error for
/// a miscompile
fn verify(module: &ModuleIr) -> Result<()> {
    if module.name.init_symbol().is_none() {
        bail!(
            "python has no way to load an extension module named `{}`: the init function it would \
             look for has a name C cannot spell",
            module.name.dotted()
        );
    }
    if let Err(errors) = verify_module(module) {
        let detail = errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n  ");
        bail!("the generated IR is not well-formed:\n  {detail}");
    }
    Ok(())
}

/// compile a module to a native extension in `out_dir`
///
/// the module is verified first, unconditionally: codegen is only correct for
/// verified BIR, so skipping the check would trade a clear error for a
/// miscompile
pub fn build_module(module: &ModuleIr, toolchain: &Toolchain, out_dir: &Path) -> Result<Artifact> {
    verify(module)?;
    compile_emitted(
        &module.name,
        &by_codegen_c::emit_module(module),
        by_rt::BY_H,
        toolchain,
        out_dir,
    )
}

/// what [`Prepared::identity`] holds, for the module `name` compiled from `c` against the
/// runtime header `header`
fn identity(name: &by_ir::ModuleName, c: &str, header: &str, toolchain: &Toolchain) -> Vec<u8> {
    let command = compile_command(
        toolchain,
        &name.relative_path(".c"),
        &toolchain.extension_path(name),
        Path::new("."),
    );
    let mut identity = Vec::new();
    for part in [header, c, &toolchain.compiler]
        .into_iter()
        .chain(command.iter().map(String::as_str))
    {
        identity.extend_from_slice(&(part.len() as u64).to_le_bytes());
        identity.extend_from_slice(part.as_bytes());
    }
    identity
}

/// write `c`, the C of the module `name`, and the runtime header `header` it includes into
/// `out_dir`, and compile it to the module's extension there, unless the extension there was
/// compiled from exactly this
fn compile_emitted(
    name: &by_ir::ModuleName,
    c: &str,
    header: &str,
    toolchain: &Toolchain,
    out_dir: &Path,
) -> Result<Artifact> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("could not create {}", out_dir.display()))?;

    // the header stays at the root of the output tree, and the root is what is put
    // on the include path — so one copy serves every artefact however deep its
    // package goes
    let header_path = out_dir.join(by_rt::BY_H_NAME);
    write_if_changed(&header_path, header.as_bytes())?;

    let source = out_dir.join(name.relative_path(".c"));
    create_parent(&source)?;
    write_if_changed(&source, c.as_bytes())?;

    let extension = out_dir.join(toolchain.extension_path(name));
    let record = record_path(&extension);
    // the C compiler is by far the slowest step, and the emitted C is a faithful
    // function of the optimized BIR — so an extension compiled from the same C, header,
    // compiler and command is the one a compile would write
    let identity = identity(name, c, header, toolchain);
    if !compiled_from(&extension, &record, &identity) {
        let compiled = compile_privately(name, c, header, toolchain, out_dir, &extension)?;
        fs::write(&record, record_of(&identity, &compiled))
            .with_context(|| format!("could not write {}", record.display()))?;
    }

    Ok(Artifact {
        source,
        header: header_path,
        extension: Some(extension),
        annotation: None,
        record: Some(record),
    })
}

/// compile `c` against `header` to `extension`, from copies of them that no other build writes,
/// and return the extension's bytes
///
/// the `by.h` and C in the output tree are shared by every interpreter's build of a module, so a
/// build for another interpreter can rewrite them between this build writing them and its
/// compiler reading them. compiled from copies of its own, the extension is the one `c` and
/// `header` make, which is what its record will say, and it is renamed into place whole
fn compile_privately(
    name: &by_ir::ModuleName,
    c: &str,
    header: &str,
    toolchain: &Toolchain,
    out_dir: &Path,
    extension: &Path,
) -> Result<Vec<u8>> {
    // inside the output tree, so the extension is renamed into place rather than copied
    let scratch = tempfile::Builder::new()
        .prefix(".by-compile-")
        .tempdir_in(out_dir)
        .with_context(|| format!("could not create a directory in {}", out_dir.display()))?;
    let header_path = scratch.path().join(by_rt::BY_H_NAME);
    fs::write(&header_path, header)
        .with_context(|| format!("could not write {}", header_path.display()))?;
    let source = scratch.path().join(name.relative_path(".c"));
    create_parent(&source)?;
    fs::write(&source, c).with_context(|| format!("could not write {}", source.display()))?;
    // the linker of mingw cannot write a file whose name the code page of windows does not hold, so
    // the extension gets its module's name when it is renamed into place
    let compiled = scratch.path().join("compiled.ext");
    compile(toolchain, &source, &compiled, scratch.path())?;
    let bytes =
        fs::read(&compiled).with_context(|| format!("could not read {}", compiled.display()))?;
    fs::rename(&compiled, extension)
        .with_context(|| format!("could not write {}", extension.display()))?;
    Ok(bytes)
}

/// where the record of what `extension` was compiled from is kept: beside it, so that each
/// interpreter's extension of one module has its own
fn record_path(extension: &Path) -> PathBuf {
    let mut record = extension.as_os_str().to_owned();
    record.push(".built-from");
    PathBuf::from(record)
}

/// the record of an extension holding `extension` compiled from what `identity` holds
///
/// it names the extension's bytes as well as what they were compiled from, so that an
/// extension something else wrote there since — an earlier `by` that kept no record, or a
/// copy cut short — is not taken for the one the record describes. a record is never left
/// wrong by a compile that fails or is cut short, only out of date: it still names the
/// extension it was written for, which is either still there or no longer matches
fn record_of(identity: &[u8], extension: &[u8]) -> String {
    format!(
        "{:x}\n{:x}\n",
        Sha256::digest(identity),
        Sha256::digest(extension)
    )
}

/// whether `record` says the extension at `extension` was compiled from what `identity`
/// holds, and that extension is still there
fn compiled_from(extension: &Path, record: &Path, identity: &[u8]) -> bool {
    let Ok(held) = fs::read(record) else {
        return false;
    };
    fs::read(extension).is_ok_and(|compiled| held == record_of(identity, &compiled).as_bytes())
}

/// write `contents` only if the file does not already hold exactly that
///
/// an unchanged file keeps its modification time, which is what anything watching the
/// tree goes by
fn write_if_changed(path: &Path, contents: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|existing| existing == contents) {
        return Ok(());
    }
    fs::write(path, contents).with_context(|| format!("could not write {}", path.display()))
}

/// the compiler invocation, split out so the argument list is testable without
/// running a compiler
pub fn compile_command(
    toolchain: &Toolchain,
    source: &Path,
    output: &Path,
    include_dir: &Path,
) -> Vec<String> {
    let mut args: Vec<String> = toolchain.cc.clone();
    args.push("-O2".to_string());
    args.extend(toolchain.compile_flags.iter().cloned());
    // the generated C is machine-written; warnings about it are noise the user
    // cannot act on
    args.push("-w".to_string());
    args.push(format!("-I{}", include_dir.display()));
    for dir in &toolchain.include_dirs {
        args.push(format!("-I{}", dir.display()));
    }
    for dir in &toolchain.library_dirs {
        args.push(format!("-L{}", dir.display()));
    }
    args.extend(toolchain.link_flags.iter().cloned());
    args.push(source.display().to_string());
    // after the translation unit that needs them: a linker resolving left to right has
    // nothing to take from a library it has already passed
    for library in &toolchain.link_libraries {
        args.push(library.display().to_string());
    }
    args.push("-o".to_string());
    args.push(output.display().to_string());
    args
}

fn compile(toolchain: &Toolchain, source: &Path, output: &Path, include_dir: &Path) -> Result<()> {
    let args = compile_command(toolchain, source, output, include_dir);
    let (program, rest) = args
        .split_first()
        .context("the toolchain reported an empty compiler command")?;

    let result = Command::new(program)
        .args(rest)
        .output()
        .with_context(|| format!("could not run the C compiler `{program}`"))?;

    if !result.status.success() {
        bail!(
            "the C compiler rejected the generated code\n  command: {}\n  {}",
            args.join(" "),
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use by_ir::builder::FunctionBuilder;
    use by_ir::ops::{Terminator, Value};
    use by_ir::rtype::RType;

    fn toolchain() -> Toolchain {
        Toolchain::from_probe(
            "python3",
            r#"{"cc": ["cc"], "include": ["/inc"], "libdir": ["/lib"], "ext_suffix": ".so", "platform": "linux"}"#,
        )
        .unwrap()
    }

    #[test]
    fn the_command_carries_both_include_paths_and_the_output() {
        let args = compile_command(
            &toolchain(),
            Path::new("/tmp/app.c"),
            Path::new("/tmp/app.so"),
            Path::new("/tmp"),
        );
        assert_eq!(args[0], "cc");
        assert!(
            args.contains(&"-I/tmp".to_string()),
            "the runtime header dir"
        );
        assert!(args.contains(&"-I/inc".to_string()), "the cpython headers");
        assert!(args.contains(&"-L/lib".to_string()));
        assert!(args.contains(&"-shared".to_string()));
        assert!(args.contains(&"-fPIC".to_string()));
        assert_eq!(args[args.len() - 2], "-o");
        assert_eq!(args[args.len() - 1], "/tmp/app.so");
    }

    #[test]
    fn a_windows_link_names_the_import_library_after_the_source() {
        // an unlinked `Py*` is a link error on windows rather than a symbol the loader
        // fills in, and a linker resolving left to right takes nothing from a library
        // it has already passed
        let toolchain = Toolchain::from_probe(
            "python3",
            r#"{"cc": ["cc"], "include": ["C:\\py\\Include"], "libdir": [], "libs": ["C:\\py\\libs\\python312.lib"], "ext_suffix": ".pyd", "platform": "win32"}"#,
        )
        .unwrap();
        let args = compile_command(
            &toolchain,
            Path::new("app.c"),
            Path::new("app.pyd"),
            Path::new("build"),
        );
        let source = args.iter().position(|arg| arg == "app.c").unwrap();
        let library = args
            .iter()
            .position(|arg| arg == r"C:\py\libs\python312.lib")
            .expect("the import library is on the command");
        assert!(source < library, "{args:?}");
        assert!(!args.contains(&"-fPIC".to_string()), "{args:?}");
    }

    #[test]
    fn ill_formed_ir_is_refused_before_any_file_is_written() {
        let mut builder = FunctionBuilder::new("bad", RType::INT);
        // returning a float from an int function
        builder.terminate(Terminator::Return(Value::Float(1.0)));
        let module = ModuleIr {
            name: by_ir::ModuleName::new("bad"),
            functions: vec![builder.finish()],
            declined: Vec::new(),
            classes: Vec::new(),
            gradual: Vec::new(),
            promoted: Vec::new(),
            lines: None,
            fallback_source: None,
            basedpython: false,
            untranspiled: None,
            fallback_code: None,
            shims: None,
            verify_install: true,
            follow_recursion_limit: true,
        };
        let dir = std::env::temp_dir().join("by_build_refuses_test");
        let _ = fs::remove_dir_all(&dir);
        let error = build_module(&module, &toolchain(), &dir).unwrap_err();
        assert!(error.to_string().contains("not well-formed"));
        assert!(!dir.exists(), "nothing is written for ill-formed IR");
    }

    /// an extension is a function of the compiler as well as of its command: two compilers one
    /// command runs, one upgraded in place, build two extensions
    #[test]
    fn an_extension_s_identity_names_the_compiler() {
        let prepared = Prepared {
            module: lower(
                "def f() -> int:\n    return 1\n",
                "identity",
                &Options::default(),
                None,
            )
            .unwrap(),
            c: String::new(),
        };
        let before = toolchain();
        let upgraded = Toolchain {
            compiler: "cc version 2".to_owned(),
            ..toolchain()
        };
        assert_ne!(prepared.identity(&before), prepared.identity(&upgraded));
    }

    /// the C of a module `name` whose `answer()` returns `expression`, which may use what
    /// `by.h` defines
    fn answering(name: &by_ir::ModuleName, expression: &str) -> String {
        format!(
            "#include \"by.h\"\n\
             static PyObject *answer(PyObject *self, PyObject *unused) {{\n\
             (void)self; (void)unused; return PyLong_FromLong({expression});\n}}\n\
             static PyMethodDef methods[] = {{{{\"answer\", answer, METH_NOARGS, NULL}}, \
             {{NULL, NULL, 0, NULL}}}};\n\
             static struct PyModuleDef def = {{PyModuleDef_HEAD_INIT, \"{name}\", NULL, -1, \
             methods, NULL, NULL, NULL, NULL}};\n\
             PyMODINIT_FUNC PyInit_{name}(void) {{ return PyModule_Create(&def); }}\n",
            name = name.dotted()
        )
    }

    /// what `answer()` of each of the modules `names` returns, imported from `dir`
    fn answers(python: &str, dir: &Path, names: &[by_ir::ModuleName]) -> Result<String> {
        let output = Command::new(python)
            .arg("-c")
            .arg(
                "import importlib, sys; sys.path.insert(0, sys.argv[1]); \
                 print(*(importlib.import_module(name).answer() for name in sys.argv[2:]))",
            )
            .arg(dir)
            .args(names.iter().map(by_ir::ModuleName::dotted))
            .output()?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// the header is one file for the whole tree, so a build that finds it changed recompiles
    /// every module, not only the first to write it: an extension compiled against another
    /// header disagrees with it about every struct and inline function they share
    #[test]
    #[expect(
        clippy::print_stderr,
        reason = "a skip notice belongs on the test harness's stderr"
    )]
    fn every_module_compiled_against_another_header_is_recompiled() {
        let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
        let toolchain = match Toolchain::probe(&python) {
            Ok(toolchain) => toolchain,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let names = ["header_first", "header_second"].map(by_ir::ModuleName::new);
        let build = |header: &str| -> Result<String> {
            for name in &names {
                compile_emitted(
                    name,
                    &answering(name, "BY_TEST_ANSWER"),
                    header,
                    &toolchain,
                    dir.path(),
                )?;
            }
            answers(&python, dir.path(), &names)
        };

        match build("#include <Python.h>\n#define BY_TEST_ANSWER 1\n") {
            Ok(answered) => assert_eq!(answered, "1 1"),
            Err(error) => {
                eprintln!("skipping: no working C toolchain ({error})");
                return;
            }
        }
        assert_eq!(
            build("#include <Python.h>\n#define BY_TEST_ANSWER 2\n").unwrap(),
            "2 2"
        );
    }

    /// every interpreter's build of a module writes the same `by.h` and C into the tree, so a
    /// build for another interpreter can rewrite them after this one wrote them and before its
    /// compiler reads them. the extension is still compiled from what this build was handed,
    /// which is what its record says it was compiled from
    ///
    /// the other build is stood in for by a compiler command that rewrites both files in the
    /// tree before it runs the compiler
    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::print_stderr,
        reason = "a skip notice belongs on the test harness's stderr"
    )]
    fn an_extension_is_compiled_from_what_its_build_wrote_however_the_tree_changes() {
        let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
        let toolchain = match Toolchain::probe(&python) {
            Ok(toolchain) => toolchain,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let name = by_ir::ModuleName::new("rewritten_meanwhile");
        let names = [name.clone()];
        let c = answering(&name, "BY_TEST_ANSWER");
        let header = "#include <Python.h>\n#define BY_TEST_ANSWER 1\n";
        if let Err(error) =
            compile_emitted(&name, &c, header, &toolchain, &dir.path().join("plain"))
        {
            eprintln!("skipping: no working C toolchain ({error})");
            return;
        }

        let other_c = dir.path().join("other.c");
        let other_header = dir.path().join("other.h");
        fs::write(&other_c, answering(&name, "BY_TEST_ANSWER + 10")).unwrap();
        fs::write(
            &other_header,
            "#include <Python.h>\n#define BY_TEST_ANSWER 2\n",
        )
        .unwrap();
        let tree = dir.path().join("tree");
        let mut rewriting = toolchain.clone();
        rewriting.cc = [
            "sh",
            "-c",
            r#"cp "$1" "$2" && cp "$3" "$4" && shift 4 && exec "$@""#,
            "sh",
        ]
        .map(str::to_owned)
        .into_iter()
        .chain(
            [
                other_c,
                tree.join(name.relative_path(".c")),
                other_header,
                tree.join(by_rt::BY_H_NAME),
            ]
            .map(|path| path.display().to_string()),
        )
        .chain(toolchain.cc.iter().cloned())
        .collect();

        compile_emitted(&name, &c, header, &rewriting, &tree).unwrap();
        assert_eq!(answers(&python, &tree, &names).unwrap(), "1");
    }

    /// `frozendict` is a builtin from 3.15, past ty's newest python, so the conversion its
    /// annotation makes is only written where the module is analysed at the interpreter's
    /// version. no interpreter is run: the one named is only asked to compile the twin,
    /// and an artefact without that runs the source
    #[test]
    fn the_twin_is_analysed_at_the_interpreter_s_version() {
        let toolchain = Toolchain::from_probe(
            "by-build-no-such-python",
            r#"{"cc": ["cc"], "include": [], "libdir": [], "ext_suffix": ".so", "platform": "linux", "version": "3.15"}"#,
        )
        .unwrap();
        let module = lower(
            "a: frozendict[str, str] = {}\n",
            "twin_version",
            &Options::default(),
            Some(&toolchain),
        )
        .unwrap();
        let twin = module.fallback_source.unwrap_or_default();
        assert!(twin.contains("frozendict()"), "{twin}");
    }

    #[test]
    fn the_twin_of_a_module_on_its_own_is_transpiled_as_its_options_say() {
        let twin = |compatibility: bool| {
            lower(
                "protocol Named:\n    def name(self) -> str: ...\n",
                "twin_options",
                &Options {
                    fallback: Some(by_transforms::Config {
                        compatibility,
                        ..by_transforms::Config::default()
                    }),
                    ..Options::default()
                },
                None,
            )
            .unwrap()
            .fallback_source
            .unwrap_or_default()
        };
        let (own, compatible) = (twin(false), twin(true));
        assert!(compatible.contains("class Named(Protocol)"), "{compatible}");
        assert!(!own.contains("(Protocol)"), "{own}");
    }

    #[test]
    fn a_module_that_does_not_transpile_is_refused_where_the_transpile_refuses_it() {
        let error = lower(
            "import json\n\ndef _lazy_module():\n    return json\n",
            "refused",
            &Options::default(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("could not transpile for the interpreted fallback: refused.by:3: "),
            "{error}"
        );
    }
}
