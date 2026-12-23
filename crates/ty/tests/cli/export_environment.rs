//! `by export-environment`: an environment packed on one machine, checked against on another
//!
//! the environments are made of a shell script answering what `by` asks an interpreter, so that
//! each is laid out as its test needs it, whatever python runs the tests. what a real one is asked is
//! tested with the one that does

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

use ty_static::EnvVars;

use crate::common::{by_command, by_executable, without_user_configuration};

/// a machine the project runs on, and the one its editor is on, as two directories
struct Machines {
    _directory: tempfile::TempDir,
    root: PathBuf,
}

impl Machines {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("a directory");
        let root = dunce::canonicalize(directory.path()).expect("a directory");
        for name in ["target/app", "editor", "out"] {
            fs::create_dir_all(root.join(name)).expect("a directory");
        }
        fs::write(root.join("target/app/ty.toml"), "").expect("a configuration");
        Self {
            _directory: directory,
            root,
        }
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// write `text` to `path`, `{root}` in it standing for the directory both machines are in
    fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().expect("a file is in a directory")).expect("a directory");
        fs::write(
            path,
            text.replace("{root}", &self.root.display().to_string()),
        )
        .expect("a file");
    }

    /// an interpreter at `prefix` on the target, whose `sys.prefix` that is
    fn interpreter(&self, prefix: &str) {
        self.interpreter_called("python3", prefix);
    }

    fn interpreter_called(&self, name: &str, prefix: &str) {
        let packages = format!("{prefix}/lib/python3.13/site-packages");
        self.interpreter_searching(name, prefix, &packages);
    }

    /// an interpreter at `prefix` that has its packages in `packages`
    fn interpreter_searching(&self, name: &str, prefix: &str, packages: &str) {
        self.interpreter_saying(name, prefix, None, &[packages]);
    }

    /// an interpreter at `prefix` that searches `searched`, one of which can be `user_site`, where
    /// its user has packages of their own
    fn interpreter_saying(
        &self,
        name: &str,
        prefix: &str,
        user_site: Option<&str>,
        searched: &[&str],
    ) {
        let absolute = |directory: &&str| self.path(directory).display().to_string();
        let searched: Vec<String> = searched.iter().map(absolute).collect();
        let is_user_site_enabled = u8::from(user_site.is_some());
        let user_site = user_site.as_ref().map(absolute).unwrap_or_default();
        let prefix = self.path(prefix);
        let path = prefix.join("bin").join(name);
        fs::create_dir_all(prefix.join("bin")).expect("a directory");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf 'starting\\000by\\0003\\00013\\000%s\\000%s\\000{user_site}\\000{is_user_site_enabled}\\000{}\\000by\\000done\\n' '{}' '{}'\n",
                searched.join("\\000"),
                prefix.display(),
                path.display(),
            ),
        )
        .expect("an interpreter");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("a permission");
    }

    /// `by export-environment` run in the project on the target, for the editor's
    /// `editor/environment` and its copy of the project, `editor/app`
    fn export(&self, extra: &[&str]) -> Output {
        self.export_to(
            &self.path("editor/environment").display().to_string(),
            &self.map(),
            extra,
        )
    }

    /// the project on the target, and the editor's copy of it
    fn map(&self) -> String {
        format!(
            "{}={}",
            self.path("target/app").display(),
            self.path("editor/app").display()
        )
    }

    /// [`Self::export`] where `PYTHONPATH` is `python_path`
    fn export_searching(&self, python_path: &Path) -> Output {
        self.exporting(
            &self.path("editor/environment").display().to_string(),
            &self.map(),
        )
        .env("PYTHONPATH", python_path)
        .output()
        .expect("by runs")
    }

    fn export_to(&self, installed_at: &str, map: &str, extra: &[&str]) -> Output {
        self.exporting(installed_at, map)
            .args(extra)
            .output()
            .expect("by runs")
    }

    fn exporting(&self, installed_at: &str, map: &str) -> Command {
        let mut command = by(&self.path("target/app"));
        command
            .arg("export-environment")
            .arg("--out")
            .arg(self.path("out"))
            .args(["--installed-at", installed_at, "--map", map]);
        command
    }

    /// whether the environment is another than the one of `fingerprint`, and the fingerprint it has
    #[track_caller]
    fn is_another_than(&self, fingerprint: &str) -> (bool, String) {
        succeeds(&self.export(&["--unless", fingerprint]));
        let description = self.description();
        let now = description["fingerprint"].as_str().expect("a fingerprint");
        (description["changed"] == true, now.to_owned())
    }

    /// that the project is checked the same in both places once it and its environment have moved,
    /// against `python` where it was
    #[track_caller]
    fn is_checked_there_as_here(&self, python: &Path) -> String {
        let original = check(&self.path("target/app"), python);
        self.arrive();
        let there = check(&self.path("editor/app"), &self.path("editor/environment"));
        assert_eq!(there, original);
        original
    }

    fn description(&self) -> Value {
        let text = fs::read_to_string(self.path("out/environment.json")).expect("a description");
        serde_json::from_str(&text).expect("a description is json")
    }

    /// what the archive holds, by name, `None` for a directory
    fn archive(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        let file = fs::File::open(self.path("out/environment.zip")).expect("an archive");
        let mut archive = zip::ZipArchive::new(file).expect("an archive");
        (0..archive.len())
            .map(|index| {
                let mut file = archive.by_index(index).expect("an entry");
                let content = file.is_file().then(|| {
                    let mut content = Vec::new();
                    file.read_to_end(&mut content).expect("an entry");
                    content
                });
                let name = file.name().expect("a name").into_owned();
                (name, content)
            })
            .collect()
    }

    /// what the archive holds as text at `name`
    #[track_caller]
    fn archived(&self, name: &str) -> String {
        let content = self.archive().remove(name).flatten();
        String::from_utf8(content.unwrap_or_else(|| panic!("no `{name}` in the archive")))
            .expect("text")
    }

    /// move the project to the editor's machine, whose copy of it has no environment, and unpack
    /// the archive there, leaving nothing of the target
    fn arrive(&self) {
        let file = fs::File::open(self.path("out/environment.zip")).expect("an archive");
        zip::ZipArchive::new(file)
            .expect("an archive")
            .extract(self.path("editor/environment"))
            .expect("an archive that unpacks");
        fs::rename(self.path("target/app"), self.path("editor/app")).expect("a project");
        let environment = self.path("editor/app/.venv");
        if environment.exists() {
            fs::remove_dir_all(environment).expect("an environment");
        }
        fs::remove_dir_all(self.path("target")).expect("a target");
    }
}

/// `by` in `directory`, finding no python but the one it is told of
fn by(directory: &Path) -> Command {
    let mut command = by_command();
    command
        .current_dir(directory)
        .env("BY_NO_PROJECT_SERVER", "1")
        .env("NO_COLOR", "1")
        .env_remove("VIRTUAL_ENV")
        .env_remove("CONDA_PREFIX")
        .env_remove("PYTHONPATH")
        .env_remove("PYTHON");
    command
}

/// what `by check` reports of the project in `directory` against `python`
fn check(directory: &Path, python: &Path) -> String {
    check_by(by(directory), python)
}

fn check_by(mut by: Command, python: &Path) -> String {
    let output = by
        .args(["check", "--output-format", "concise", "--python"])
        .arg(python)
        .output()
        .expect("by runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("WARN"), "{stderr}");
    String::from_utf8(output.stdout).expect("text")
}

fn link(to: impl AsRef<Path>, at: &Path) {
    symlink(to, at).expect("a link");
}

#[track_caller]
fn succeeds(output: &Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// a venv that sees its base's packages, with editable installs of every kind, reads the same once
/// it is on another machine and nothing of this one is there. each module is in every directory
/// searched after the one it is named for, so one searched out of its turn gives another type
#[test]
fn an_unpacked_environment_is_checked_against_as_the_original_is() {
    let machines = Machines::new();
    machines.interpreter("target/app/.venv");
    machines.interpreter("target/base");
    machines.write(
        "target/app/.venv/pyvenv.cfg",
        "home = {root}/target/base/bin\ninclude-system-site-packages = true\nversion = 3.13.1\n",
    );
    let venv = "target/app/.venv/lib/python3.13/site-packages";
    let base = "target/base/lib/python3.13";

    // in the order they are searched. an import hook's entry is right behind the packages holding
    // it, and the directories of the other `.pth` files follow, in the order of the files
    let searched = [
        ("in_venv", venv.to_owned()),
        ("in_built_project", "target/app/build/lib".to_owned()),
        ("in_built", "target/built/tree".to_owned()),
        ("in_project", "target/app/libs/inner/src".to_owned()),
        ("in_outer", "target/outer/src".to_owned()),
        ("in_relative", format!("{venv}/vendored")),
        ("in_checkout", "target/app/.venv/src/checkout".to_owned()),
        ("in_base", format!("{base}/site-packages")),
        ("in_base_editable", "target/base_editable".to_owned()),
    ];
    for (index, (_, directory)) in searched.iter().enumerate() {
        for (module, _) in &searched[..=index] {
            machines.write(
                &format!("{directory}/{module}.py"),
                &format!("class In{index}: ...\n\nwhere = In{index}()\n"),
            );
        }
    }
    machines.write(&format!("{base}/os.py"), "");
    // the same directory again, which is searched once
    link("lib", &machines.path("target/app/.venv/lib64"));

    let names = |modules: std::ops::Range<usize>| {
        let modules: serde_json::Map<String, Value> = searched[modules]
            .iter()
            .map(|(name, _)| ((*name).to_owned(), serde_json::json!(["."])))
            .collect();
        serde_json::json!({ "installs": modules }).to_string()
    };
    machines.write("target/built/tree/_by_build.json", &names(0..3));
    machines.write(
        "target/app/build/_by_build.json",
        &names(0..2).replace("\".\"", "\"lib\""),
    );
    for (name, build) in [("a", "built/tree"), ("b", "app/build")] {
        machines.write(&format!("{venv}/_by_editable_{name}.py"), "");
        machines.write(
            &format!("{venv}/_{name}.pth"),
            &format!("import _by_editable_{name}; _by_editable_{name}.install(\"{{root}}/target/{build}\")\n"),
        );
    }
    machines.write(
        &format!("{venv}/m.pth"),
        "# a comment\nimport sys\n\n{root}/target/app/libs/inner/src\n{root}/target/outer/src\n\
         {root}/target/gone\nvendored\n",
    );
    machines.write(
        &format!("{venv}/n.pth"),
        "{root}/target/app/.venv/src/checkout\n",
    );
    machines.write(
        &format!("{base}/site-packages/z.pth"),
        "../../../../base_editable\n",
    );

    // stubs of their own distribution, a typed package, and a module that is only an extension
    machines.write(&format!("{venv}/stubbed/__init__.py"), "value = 1\n");
    machines.write(
        &format!("{venv}/stubbed-stubs/__init__.pyi"),
        "value: bytes\n",
    );
    machines.write(&format!("{venv}/typed/py.typed"), "");
    machines.write(&format!("{venv}/typed/__init__.py"), "value: int = 1\n");
    machines.write(
        &format!("{venv}/native.cpython-313-darwin.so"),
        "\x7fELF\0\0code",
    );
    machines.write(
        &format!("{venv}/native-1.0.dist-info/METADATA"),
        "Name: native\n",
    );
    machines.write(
        &format!("{venv}/native-1.0.dist-info/RECORD"),
        "native.cpython-313-darwin.so,,\n",
    );

    let mut main = "import native\nimport absent\nimport stubbed\nimport typed\n\n\
                    reveal_type(stubbed.value)\nreveal_type(typed.value)\n"
        .to_owned();
    for (module, _) in &searched {
        write!(main, "import {module}\n\nreveal_type({module}.where)\n").expect("a line");
    }
    machines.write("target/app/main.py", &main);

    let original = check(
        &machines.path("target/app"),
        &machines.path("target/app/.venv"),
    );
    for index in 0..searched.len() {
        assert!(
            original.contains(&format!("Revealed type: `In{index}`")),
            "{index}: {original}"
        );
    }
    assert!(original.contains("Revealed type: `bytes`"), "{original}");

    let output = machines.export(&[]);
    succeeds(&output);
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    let description = machines.description();
    assert_eq!(description["changed"], true);
    assert_eq!(description["pythonVersion"], "3.13");
    assert_eq!(
        description["prefix"].as_str().map(PathBuf::from),
        Some(machines.path("target/app/.venv"))
    );
    assert_eq!(
        description["python"].as_str().map(PathBuf::from),
        Some(machines.path("target/app/.venv/bin/python3"))
    );
    assert_eq!(
        description["pythonPlatform"],
        if cfg!(target_os = "macos") {
            "darwin"
        } else {
            std::env::consts::OS
        }
    );
    assert_eq!(
        machines.archived("lib/python3.13/site-packages/m.pth"),
        format!(
            "# a comment\nimport sys\n\n{root}/app/libs/inner/src\n{root}/environment/editable/3\n\
             # {target}/gone\n{root}/environment/lib/python3.13/site-packages/vendored\n",
            root = machines.path("editor").display(),
            target = machines.path("target").display(),
        )
    );
    assert_eq!(
        machines.archive()["lib/python3.13/site-packages/native.cpython-313-darwin.so"],
        Some(Vec::new())
    );
    // of the project nothing is packed
    assert!(
        machines
            .archive()
            .keys()
            .all(|name| !name.contains("inner") && !name.contains("lib/in_built_project")),
    );

    machines.arrive();
    assert_eq!(
        check(
            &machines.path("editor/app"),
            &machines.path("editor/environment")
        ),
        original
    );
}

/// a python of debian's has its packages in `dist-packages`, one directory for its version and one
/// for every python 3
#[test]
fn a_system_python_s_packages_are_unpacked_in_the_order_they_are_searched() {
    let machines = Machines::new();
    machines.interpreter("target/usr");
    machines.write("target/usr/lib/python3.13/os.py", "");
    for (index, directory) in ["python3.13/dist-packages", "python3/dist-packages"]
        .into_iter()
        .enumerate()
    {
        machines.write(
            &format!("target/usr/lib/{directory}/shared.py"),
            &format!("class In{index}: ...\n\nwhere = In{index}()\n"),
        );
        machines.write(
            &format!("target/usr/lib/{directory}/only{index}.py"),
            "value: int = 1\n",
        );
    }
    machines.write(
        "target/app/main.py",
        "import only0\nimport only1\nimport shared\n\nreveal_type(shared.where)\n\
         reveal_type(only0.value)\nreveal_type(only1.value)\n",
    );
    let python = machines.path("target/usr/bin/python3");

    succeeds(&machines.export(&["--python", &python.display().to_string()]));
    let archive = machines.archive();
    assert!(archive.contains_key("lib/python3.13/site-packages/only0.py"));
    assert!(archive.contains_key("extended/1/lib/python3.13/site-packages/only1.py"));
    // the standard library is there without the packages installed inside it
    assert!(archive.contains_key("python/lib/python3.13/os.py"));
    assert!(!archive.keys().any(|name| name.contains("dist-packages")));

    let report = machines.is_checked_there_as_here(&python);
    assert!(report.contains("Revealed type: `In0`"), "{report}");
    assert!(!report.contains("import-not-found"), "{report}");
}

/// a prefix can hold the packages of several pythons, as `/usr/local` does those debian installs for
/// its own beside those of one built there. the interpreter says which of them are its own, named by
/// its path, by `PYTHON`, or by a name `PATH` finds it by, which a directory beside it can have
#[test]
fn the_packages_are_those_of_the_python_that_runs_and_not_of_one_beside_it() {
    let machines = Machines::new();
    for minor in 9..=15 {
        machines.write(&format!("target/usr/lib/python3.{minor}/os.py"), "");
        machines.write(
            &format!("target/usr/lib/python3.{minor}/site-packages/mine.py"),
            &format!("class In{minor}: ...\n\nwhere = In{minor}()\n"),
        );
    }
    machines.interpreter_called("python3.13", "target/usr");
    link("python3.13", &machines.path("target/usr/bin/python3"));
    machines.write(
        "target/app/main.py",
        "import mine\n\nreveal_type(mine.where)\n",
    );
    machines.write("target/app/python3.13/notes.txt", "");

    let editor = machines.path("editor/environment").display().to_string();
    let map = format!(
        "{}={}",
        machines.path("target/app").display(),
        machines.path("editor/app").display()
    );
    let mut fingerprints = Vec::new();
    for name in ["python3", "python3.13"] {
        let python = machines.path("target/usr/bin").join(name);
        let mut by_path = machines.exporting(&editor, &map);
        by_path.arg("--python").arg(&python);
        let mut by_variable = machines.exporting(&editor, &map);
        by_variable.env("PYTHON", &python);
        let mut by_name = machines.exporting(&editor, &map);
        by_name
            .args(["--python", name])
            .env("PATH", machines.path("target/usr/bin"));
        for mut command in [by_path, by_variable, by_name] {
            succeeds(&command.output().expect("by runs"));
            let archive = machines.archive();
            assert!(
                String::from_utf8_lossy(
                    archive["lib/python3.13/site-packages/mine.py"]
                        .as_deref()
                        .expect("a file")
                )
                .contains("In13"),
            );
            fingerprints.push(machines.description()["fingerprint"].clone());
        }
    }
    // a bare name is said as the path it stands for, so that one is no other environment either
    assert_eq!(fingerprints[0], fingerprints[1]);
    assert_eq!(fingerprints[2..], vec![fingerprints[3].clone(); 4]);

    let report = machines.is_checked_there_as_here(&machines.path("target/usr/bin/python3.13"));
    assert!(report.contains("Revealed type: `In13`"), "{report}");
}

/// what a container sets `PYTHONPATH` to is searched there before the packages, and the editor's
/// `by` is told of it by the environment, there being no such variable where it runs
#[test]
fn the_directories_on_pythonpath_are_searched_on_the_editor_s_machine_too() {
    let (machines, packages) = with_a_venv();
    let searched = [
        ("in_tools", "target/app/tools"),
        ("in_ros", "target/ros/packages"),
        ("in_checkout", "target/checkout/src"),
        ("in_venv", packages),
    ];
    for (index, (_, directory)) in searched.iter().enumerate() {
        for (module, _) in &searched[..=index] {
            machines.write(
                &format!("{directory}/{module}.py"),
                &format!("class In{index}: ...\n\nwhere = In{index}()\n"),
            );
        }
    }
    // named by a `.pth` too, and packed once
    machines.write(&format!("{packages}/c.pth"), "{root}/target/checkout/src\n");
    let mut main = String::new();
    for (module, _) in &searched {
        write!(main, "import {module}\n\nreveal_type({module}.where)\n").expect("a line");
    }
    machines.write("target/app/main.py", &main);
    let python_path = ["app/tools", "ros/packages", "gone", "checkout/src"]
        .map(|directory| machines.path("target").join(directory));
    let python_path = std::env::join_paths(python_path).expect("directories");

    let mut there = by(&machines.path("target/app"));
    there.env("PYTHONPATH", &python_path);
    let original = check_by(there, &machines.path("target/app/.venv"));
    for index in 0..searched.len() {
        assert!(
            original.contains(&format!("Revealed type: `In{index}`")),
            "{index}: {original}"
        );
    }

    let output = machines.export_searching(Path::new(&python_path));
    succeeds(&output);
    let editor = machines.path("editor").display().to_string();
    let named: Vec<String> = machines
        .archived("pyvenv.cfg")
        .lines()
        .filter_map(|line| line.strip_prefix("python-path = "))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        named,
        [
            format!("{editor}/app/tools"),
            format!("{editor}/environment/editable/1"),
            format!("{editor}/environment/editable/0"),
        ]
    );
    machines.arrive();
    let environment = machines.path("editor/environment");
    assert_eq!(check(&machines.path("editor/app"), &environment), original);
}

/// a container that sets `PYTHONPATH` to the project itself leaves it the project's own in the editor
/// too, whose type functions are refused for the interpreter it has none of and nothing else
#[test]
fn a_project_that_pythonpath_names_is_first_party_on_the_editor_s_machine() {
    let (machines, _) = with_a_venv();
    machines.write("target/app/shapes/__init__.by", "sealed class Shape: ...\n");
    machines.write(
        "target/app/circles/__init__.by",
        "from shapes import Shape\n\n\nclass Circle(Shape): ...\n",
    );
    machines.write(
        "target/app/main.by",
        "type def Same[T] -> type[int]:\n    return T\n\n\ndef f(a: Same[int]): ...\n",
    );
    let output = machines.export_searching(&machines.path("target/app"));
    succeeds(&output);
    let editor = machines.path("editor/app");
    assert!(
        machines
            .archived("pyvenv.cfg")
            .lines()
            .any(|line| line == format!("python-path = {}", editor.display()))
    );
    machines.arrive();
    let report = check(&editor, &machines.path("editor/environment"));
    assert!(report.contains("holds no python interpreter"), "{report}");
    assert!(report.contains("Found 1 diagnostic"), "{report}");
}

/// a `python3` on `PATH` that is a link, or a script, into an environment elsewhere is what `by run`
/// runs on, and says which environment that is, whatever packages there are beside it. where another
/// environment is named that is none, it is refused rather than replaced by it
#[test]
fn a_python_on_path_that_leads_elsewhere_says_which_environment_it_is_of() {
    let (machines, packages) = with_a_venv();
    let environment = "target/elsewhere";
    machines.write("target/app/main.by", "import installed\n");
    fs::rename(
        machines.path("target/app/.venv"),
        machines.path(environment),
    )
    .expect("an environment");
    machines.interpreter(environment);
    let packages = packages.replace("target/app/.venv", environment);
    assert!(machines.path(&packages).join("installed.py").is_file());
    let python = machines.path(environment).join("bin/python3");
    let on_path = machines.path("target/bin/python3");
    fs::create_dir_all(machines.path("target/bin")).expect("a directory");

    for (is_link, is_beside_packages) in [(true, false), (false, false), (false, true)] {
        if is_beside_packages {
            machines.write("target/lib/python3.13/site-packages/beside.py", "");
        } else if is_link {
            link(&python, &on_path);
        } else {
            fs::remove_file(&on_path).expect("a link");
            machines.write(
                "target/bin/python3",
                &format!("#!/bin/sh\nexec {} \"$@\"\n", python.display()),
            );
            fs::set_permissions(&on_path, fs::Permissions::from_mode(0o755)).expect("a permission");
        }
        let exported = |virtual_env: Option<&str>| {
            let mut command = machines.exporting(
                "/env",
                &format!("{}=/app", machines.path("target/app").display()),
            );
            command.env("PATH", machines.path("target/bin"));
            if let Some(virtual_env) = virtual_env {
                command.env("VIRTUAL_ENV", virtual_env);
            }
            command.output().expect("by runs")
        };
        succeeds(&exported(None));
        assert_eq!(
            machines.description()["prefix"].as_str().map(PathBuf::from),
            Some(machines.path(environment))
        );
        let archive = machines.archive();
        assert!(
            archive.contains_key("lib/python3.13/site-packages/installed.py")
                && !archive.keys().any(|name| name.ends_with("beside.py")),
            "{:?}",
            archive.keys()
        );
        let refused = exported(Some("/nope"));
        assert!(!refused.status.success());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains("VIRTUAL_ENV"), "{stderr}");
    }
}

/// a python can have its packages in another prefix than its own, as homebrew's has them where its
/// link on `PATH` is: those are the environment, and not what its own prefix holds
#[test]
fn a_python_that_has_its_packages_outside_its_prefix_is_packed_with_them() {
    let machines = Machines::new();
    machines.write("target/brew/lib/python3.13/site-packages/brewed.py", "");
    machines.write("target/brew/keg/lib/python3.13/site-packages/keg.py", "");
    machines.interpreter_searching(
        "python3",
        "target/brew/keg",
        "target/brew/lib/python3.13/site-packages",
    );
    let bin = machines.path("target/brew/bin");
    fs::create_dir_all(&bin).expect("a directory");
    link("../keg/bin/python3", &bin.join("python3"));

    let map = format!("{}=/app", machines.path("target/app").display());
    let mut on_path = machines.exporting("/env", &map);
    on_path.env("PATH", &bin);
    let mut named = machines.exporting("/env", &map);
    named.arg("--python").arg(bin.join("python3"));
    for mut command in [on_path, named] {
        succeeds(&command.output().expect("by runs"));
        let archive = machines.archive();
        assert!(
            archive.contains_key("lib/python3.13/site-packages/brewed.py")
                && !archive.keys().any(|name| name.ends_with("keg.py")),
            "{:?}",
            archive.keys()
        );
    }
}

/// the packages a python's user installed for themselves are part of what it runs with, and are
/// searched on the editor's machine where the python searches them: before those of its own, but
/// after a virtual environment's
#[test]
fn the_packages_of_a_python_s_user_are_unpacked_in_the_order_they_are_searched() {
    let user = "target/home/.local/lib/python3.13/site-packages";
    let own = "target/usr/lib/python3.13/site-packages";
    let venv = "target/venv/lib/python3.13/site-packages";
    for (prefix, searched) in [
        ("target/usr", &[user, own][..]),
        ("target/venv", &[venv, user, own][..]),
    ] {
        let machines = Machines::new();
        machines.interpreter("target/usr");
        machines.interpreter_saying("python3", prefix, Some(user), searched);
        machines.write(
            "target/venv/pyvenv.cfg",
            "home = {root}/target/usr/bin\ninclude-system-site-packages = true\nversion = 3.13.1\n",
        );
        let main: Vec<String> = (0..searched.len())
            .map(|index| format!("import from{index}\n\nreveal_type(from{index}.where)\n"))
            .collect();
        machines.write("target/app/main.py", &main.join("\n"));
        for (index, directory) in searched.iter().enumerate() {
            // each module is in every directory searched after the one it is named for
            for module in 0..=index {
                machines.write(
                    &format!("{directory}/from{module}.py"),
                    &format!("class In{index}: ...\n\nwhere = In{index}()\n"),
                );
            }
        }
        let python = machines.path(prefix).join("bin/python3");

        succeeds(&machines.export(&["--python", &python.display().to_string()]));
        machines.arrive();
        let report = check(
            &machines.path("editor/app"),
            &machines.path("editor/environment"),
        );
        for index in 0..searched.len() {
            assert!(
                report.contains(&format!("Revealed type: `In{index}`")),
                "{report}"
            );
        }
        assert!(!report.contains("unresolved-import"), "{report}");
        assert!(!report.contains("import-not-found"), "{report}");
    }
}

/// a directory's name can hold the `=` that a `--map` separates its two with, on either machine. one
/// that can be read two ways is refused, saying both
#[test]
fn a_mapped_directory_can_have_an_equals_sign_in_its_name() {
    let (machines, _) = with_a_venv();
    let app = machines.path("target/a=b");
    fs::rename(machines.path("target/app"), &app).expect("a project");
    machines.write("target/a=b/tools/tool.py", "");
    let export = |installed_at: &str, map: &str| {
        by(&app)
            .arg("export-environment")
            .arg("--out")
            .arg(machines.path("out"))
            .args(["--installed-at", installed_at, "--map", map])
            .env("PYTHONPATH", app.join("tools"))
            .output()
            .expect("by runs")
    };
    for (installed_at, to, tools) in [
        ("/env", "/editor/app", "/editor/app/tools"),
        ("/env", "/editor/c=d", "/editor/c=d/tools"),
        (r"C:\env", r"C:\app", r"C:\app\tools"),
    ] {
        succeeds(&export(installed_at, &format!("{}={to}", app.display())));
        let configuration = machines.archived("pyvenv.cfg");
        assert!(
            configuration
                .lines()
                .any(|line| line == format!("python-path = {tools}")),
            "{configuration}"
        );
    }

    let output = export("/env", "/a=/b=/c");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "both that `/b=/c` holds the files of `/a` and that `/c` holds those of `/a=/b`"
        ),
        "{stderr}"
    );
}

/// an environment uv layers over another searches its own packages, then the other's, and what
/// the other says of itself is what decides the rest
#[test]
fn an_environment_extending_another_is_unpacked_with_it() {
    let machines = Machines::new();
    for (name, more) in [
        (
            "over",
            "uv = 0.9.0\nextends-environment = {root}/target/under\n",
        ),
        ("under", ""),
    ] {
        machines.interpreter(&format!("target/{name}"));
        machines.write(
            &format!("target/{name}/pyvenv.cfg"),
            &format!("home = {{root}}/target/base/bin\nversion_info = 3.13.1\n{more}"),
        );
        for module in [name, "shared"] {
            machines.write(
                &format!("target/{name}/lib/python3.13/site-packages/{module}.py"),
                &format!("class {name}: ...\n\nwhere = {name}()\n"),
            );
        }
    }
    machines.interpreter("target/base");
    machines.write("target/base/lib/python3.13/os.py", "");
    machines.write("target/base/lib/python3.13/site-packages/hidden.py", "");
    machines.write(
        "target/app/main.py",
        "import hidden\nimport over\nimport shared\nimport under\n\nreveal_type(shared.where)\n\
         reveal_type(under.where)\n",
    );
    let python = machines.path("target/over");
    let original = check(&machines.path("target/app"), &python);
    assert!(original.contains("Revealed type: `over`"), "{original}");
    assert!(original.contains("Revealed type: `under`"), "{original}");
    assert!(original.contains("import-not-found"), "{original}");

    succeeds(&machines.export(&["--python", &python.display().to_string()]));
    machines.arrive();
    assert_eq!(
        check(
            &machines.path("editor/app"),
            &machines.path("editor/environment")
        ),
        original
    );
}

/// a target with a venv of one package, `installed`, and the site-packages it is in
fn with_a_venv() -> (Machines, &'static str) {
    let machines = Machines::new();
    let packages = "target/app/.venv/lib/python3.13/site-packages";
    machines.interpreter("target/app/.venv");
    machines.interpreter("target/base");
    machines.write("target/base/lib/python3.13/os.py", "");
    machines.write(
        "target/app/.venv/pyvenv.cfg",
        "home = {root}/target/base/bin\nversion = 3.13.1\n",
    );
    machines.write(&format!("{packages}/installed.py"), "value: int = 1\n");
    (machines, packages)
}

/// an editor that has the environment already is told so, and is sent it again once anything about
/// it, or about where it goes, is another
#[test]
fn an_environment_the_editor_has_is_not_packed_again() {
    let (machines, packages) = with_a_venv();
    machines.write("target/outer/outer.py", "a = 1\n");
    machines.write(&format!("{packages}/a.pth"), "{root}/target/outer\n");
    succeeds(&machines.export(&[]));
    let first = machines.description();
    let fingerprint = first["fingerprint"].as_str().expect("a fingerprint");
    fs::remove_file(machines.path("out/environment.zip")).expect("an archive");

    succeeds(&machines.export(&["--unless", fingerprint]));
    let again = machines.description();
    assert_eq!(again["changed"], false);
    assert_eq!(again["fingerprint"], first["fingerprint"]);
    assert_eq!(again["pythonVersion"], "3.13");
    assert!(!machines.path("out/environment.zip").exists());

    succeeds(&machines.export_to("/elsewhere", "/a=/b", &["--unless", fingerprint]));
    assert_eq!(machines.description()["changed"], true);

    let touch = |path: &str| {
        let file = fs::File::options()
            .append(true)
            .open(machines.path(path))
            .expect("a file");
        let modified = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
        file.set_modified(modified).expect("a time");
    };
    let installed = format!("{packages}/installed.py");
    let mut fingerprint = fingerprint.to_owned();
    let lead_to = |version: &str| {
        let at = machines.path(&format!("{packages}/linked"));
        let _ = fs::remove_file(&at);
        link(machines.path("target/versions").join(version), &at);
    };
    let changes: [(&dyn Fn(), &str); 7] = [
        (
            &|| machines.write(&format!("{packages}/another.py"), ""),
            "a file more",
        ),
        (&|| touch(&installed), "a file written again"),
        (
            &|| {
                machines.write(&installed, "value: bool = True\n");
                touch(&installed);
            },
            "a file of another size, whose time is the one it had",
        ),
        (
            &|| machines.write("target/outer/outer.py", "a = 1\nb = 1\n"),
            "an editable install's file",
        ),
        (
            &|| machines.write(&format!("{packages}/a.pth"), "{root}/target/app\n"),
            "an editable install from elsewhere",
        ),
        (
            &|| {
                for (version, value) in [("one", "1"), ("two", "2")] {
                    let module = format!("target/versions/{version}/module.py");
                    machines.write(&module, &format!("value = {value}\n"));
                    touch(&module);
                }
                lead_to("one");
            },
            "a link",
        ),
        (
            &|| lead_to("two"),
            "a link that leads to files of the same names, sizes and times",
        ),
    ];
    for (change, what) in changes {
        change();
        let (changed, now) = machines.is_another_than(&fingerprint);
        assert!(changed, "{what}");
        assert_eq!(
            machines.is_another_than(&now),
            (false, now.clone()),
            "{what}"
        );
        fingerprint = now;
    }
    assert!(machines.path("out/environment.zip").exists());
    // nothing is left beside the two files
    assert_eq!(
        fs::read_dir(machines.path("out"))
            .expect("a directory")
            .count(),
        2
    );
}

/// a file that cannot be read is said to be left out, by a run that packs nothing too, and packed
/// once it can be
#[test]
fn a_file_that_cannot_be_read_is_packed_once_it_can_be() {
    let (machines, packages) = with_a_venv();
    let secret = machines.path(&format!("{packages}/secret.py"));
    let readable = |readable: bool| {
        let mode = if readable { 0o644 } else { 0 };
        fs::set_permissions(&secret, fs::Permissions::from_mode(mode)).expect("a permission");
    };
    fs::write(&secret, "secret = 1\n").expect("a file");
    readable(false);
    if fs::File::open(&secret).is_ok() {
        // root reads anything
        return;
    }
    let name = "lib/python3.13/site-packages/secret.py";
    succeeds(&machines.export(&[]));
    assert!(!machines.archive().contains_key(name));
    let fingerprint = machines.description()["fingerprint"].clone();
    let fingerprint = fingerprint.as_str().expect("a fingerprint");

    let output = machines.export(&["--unless", fingerprint]);
    assert_eq!(machines.description()["changed"], false);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("secret.py` is left out"), "{stderr}");

    readable(true);
    let output = machines.export(&["--unless", fingerprint]);
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    assert_eq!(machines.archived(name), "secret = 1\n");
}

/// the editor can have the environment written into a directory that is part of it, which what is
/// written there is not
#[test]
fn what_is_written_into_the_environment_is_not_part_of_it() {
    let (machines, packages) = with_a_venv();
    machines.write("target/outer/outer.py", "");
    machines.write(&format!("{packages}/a.pth"), "{root}/target/outer\n");
    let export = |unless: &str| {
        let output = by(&machines.path("target/app"))
            .args(["export-environment", "--installed-at", "/env", "--out"])
            .arg(machines.path("target/outer/packed"))
            .args(["--unless", unless])
            .output()
            .expect("by runs");
        succeeds(&output);
        let text = fs::read_to_string(machines.path("target/outer/packed/environment.json"))
            .expect("a description");
        serde_json::from_str::<Value>(&text).expect("json")
    };
    let first = export("none");
    let fingerprint = first["fingerprint"].as_str().expect("a fingerprint");
    let again = export(fingerprint);
    assert_eq!(again["fingerprint"], first["fingerprint"]);
    assert_eq!(again["changed"], false);
}

/// a link that leads back to where it is, or to a directory of others that lead to it, is packed as
/// what it leads to, but not again for each way there is to it, of which there is no end
#[test]
fn a_directory_is_not_packed_for_each_of_the_ways_its_links_lead_to_it() {
    let (machines, packages) = with_a_venv();
    machines.write(&format!("{packages}/pkg/__init__.py"), "");
    let at = |path: &str| machines.path(&format!("{packages}/{path}"));
    link(".", &at("pkg/itself"));
    for package in ["left", "right"] {
        machines.write(&format!("{packages}/{package}/module.py"), "");
    }
    for index in 0..10 {
        link("../right", &at(&format!("left/to{index}")));
        link("../left", &at(&format!("right/to{index}")));
    }

    let output = machines.export(&[]);
    succeeds(&output);
    let archive = machines.archive();
    let packed = |name: &str| archive.contains_key(&format!("lib/python3.13/site-packages/{name}"));
    assert!(packed("pkg/itself/__init__.py"));
    assert!(!packed("pkg/itself/itself/__init__.py"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("pkg/itself/itself` is left out of the environment: it is a link"),
        "{stderr}"
    );
    for index in 0..10 {
        assert!(packed(&format!("left/to{index}/module.py")));
        assert!(packed(&format!("right/to{index}/module.py")));
    }
    // each of the links once from the directory it is in, and once at most by way of another
    assert!(archive.len() < 150, "{}", archive.len());
}

/// a binary file is there with nothing in it, bytecode, hidden directories and other environments
/// are not there, and a link is what it links to
#[test]
fn an_archive_holds_what_the_checker_reads() {
    let (machines, packages) = with_a_venv();
    machines.write(&format!("{packages}/fast.so"), "\x7fELF\0code");
    machines.write(&format!("{packages}/late.txt"), &("a".repeat(9000) + "\0"));
    machines.write(&format!("{packages}/pkg/__init__.py"), "");
    machines.write(&format!("{packages}/pkg/templates/pkg/a.html"), "{{ a }}");
    machines.write(&format!("{packages}/pkg/__pycache__/a.cpython-313.pyc"), "");
    machines.write(&format!("{packages}/pkg/b.pyc"), "");
    machines.write(&format!("{packages}/pkg/.git/config"), "");
    // an environment is what is laid out as one, and not a package that comes with such a file
    machines.write(&format!("{packages}/pkg/nested/pyvenv.cfg"), "");
    machines.write(&format!("{packages}/pkg/nested/bin/activate"), "");
    machines.write(&format!("{packages}/pkg/sample/pyvenv.cfg"), "");
    machines.write("target/cache/linked.py", "linked = 1\n");
    machines.write("target/cache/linked_package/__init__.py", "");
    for name in ["linked.py", "linked_package", "gone.py"] {
        link(
            machines.path("target/cache").join(name),
            &machines.path(packages).join(name),
        );
    }

    let output = machines.export(&[]);
    succeeds(&output);
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    let archive = machines.archive();
    let at = "lib/python3.13/site-packages/";
    let names: Vec<&str> = archive
        .keys()
        .filter_map(|name| name.strip_prefix(at))
        .filter(|name| !name.is_empty())
        .collect();
    assert_eq!(
        names,
        [
            "fast.so",
            "installed.py",
            "late.txt",
            "linked.py",
            "linked_package/",
            "linked_package/__init__.py",
            "pkg/",
            "pkg/__init__.py",
            "pkg/sample/",
            "pkg/sample/pyvenv.cfg",
            "pkg/templates/",
            "pkg/templates/pkg/",
            "pkg/templates/pkg/a.html",
        ]
    );
    assert_eq!(archive[&format!("{at}fast.so")], Some(Vec::new()));
    assert_eq!(
        archive[&format!("{at}linked.py")].as_deref(),
        Some(&b"linked = 1\n"[..])
    );
    // only the start of a file is looked at
    assert_eq!(
        archive[&format!("{at}late.txt")].as_ref().map(Vec::len),
        Some(9001)
    );
}

/// a directory a `.pth` names is a repository, with what its owner keeps in it: what is packed is
/// what an import or the checker reads, each of whatever name, and nothing else
#[test]
fn an_archive_holds_no_more_of_a_source_directory_than_the_checker_reads() {
    let (machines, packages) = with_a_venv();
    let source = "target/checkout";
    let read = [
        ".by-manifest",
        "_by_build.json",
        "alone.py",
        "checkout.egg-info/entry_points.txt",
        "i.py",
        "namespace/module.pyi",
        "native.abi3.so",
        "nul.py",
        "other-stubs/__init__.pyi",
        "pkg/__init__.py",
        "pkg/by.typed",
        "pkg/data/colors.json",
        "pkg/model.by",
        "pkg/py.typed",
        "ı.py",
    ];
    let unread = [
        ".aws/credentials",
        ".env",
        ".git/config",
        ".netrc",
        ".venv/pyvenv.cfg",
        "a-script.py",
        "checkout.egg-info/PKG-INFO",
        "data/customers.csv",
        "id_rsa",
        "key.pem",
        "node-modules/a/index.py",
        "pkg/.env",
        "pkg/.hidden/module.py",
        "pkg/__pycache__/model.cpython-313.pyc",
        "pkg/data/secrets.json",
        "pkg/settings.toml",
        "pyproject.toml",
    ];
    for name in read.iter().chain(&unread) {
        machines.write(&format!("{source}/{name}"), "");
    }
    machines.write(&format!("{source}/_by_build.json"), "{}");
    machines.write(&format!("{source}/native.abi3.so"), "\x7fELF\0code");
    machines.write(&format!("{source}/nul.py"), "# \0\nvalue: bytes = b''\n");
    machines.write(&format!("{source}/pkg/data/colors.json"), r#"{"red": 1}"#);
    machines.write(
        &format!("{source}/pkg/model.by"),
        "import \"data/colors.json\" as colors\n\nred = colors.red\n",
    );
    machines.write(&format!("{packages}/a.pth"), "{root}/target/checkout\n");
    machines.write(
        "target/app/main.by",
        "import data\nimport pkg.data\nfrom nul import value\nfrom pkg.model import red\n\n\
         reveal_type(red)\nreveal_type(value)\n",
    );
    // to read one is to wait for whoever writes to it
    let pipe = Command::new("mkfifo")
        .arg(machines.path(&format!("{source}/pkg/pipe.py")))
        .status()
        .expect("mkfifo runs");
    assert!(pipe.success());

    let output = machines.export(&[]);
    succeeds(&output);
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    let archive = machines.archive();
    let files: Vec<&str> = archive
        .iter()
        .filter(|(_, content)| content.is_some())
        .filter_map(|(name, _)| name.strip_prefix("editable/0/"))
        .collect();
    assert_eq!(files, read);
    assert_eq!(archive["editable/0/native.abi3.so"], Some(Vec::new()));
    // a directory that holds no module is imported as a namespace
    assert!(archive.contains_key("editable/0/data/"));
    let report = machines.is_checked_there_as_here(&machines.path("target/app/.venv"));
    assert!(!report.contains("Cannot resolve"), "{report}");
    assert!(report.contains("Revealed type: `1`"), "{report}");
    assert!(report.contains("Revealed type: `bytes`"), "{report}");
}

/// a package can be in a source directory as a link alone, to where another directory that is searched
/// has it: it is packed as both, or the name the link gives it would be nowhere
#[test]
fn a_package_that_a_link_in_a_source_directory_names_is_packed_by_that_name() {
    let (machines, packages) = with_a_venv();
    machines.write("target/other/foo/__init__.py", "class Foo: ...\n");
    machines.write("target/third/inner/__init__.py", "class Inner: ...\n");
    fs::create_dir(machines.path("target/vendor")).expect("a directory");
    link("../other/foo", &machines.path("target/vendor/foo"));
    link("../other/foo", &machines.path("target/vendor/renamed"));
    link("../../third/inner", &machines.path("target/other/foo/sub"));
    link(
        machines.path(packages).join("installed.py"),
        &machines.path("target/vendor/vendored.py"),
    );
    machines.write(
        &format!("{packages}/a.pth"),
        "{root}/target/vendor\n{root}/target/other\n{root}/target/third\n",
    );
    machines.write(
        "target/app/main.py",
        "from foo import Foo\nfrom renamed import Foo as Renamed\nfrom foo.sub import Inner\n\
         from vendored import value\n\n\
         reveal_type(Foo())\nreveal_type(Renamed())\nreveal_type(Inner())\nreveal_type(value)\n",
    );

    let output = machines.export(&[]);
    succeeds(&output);
    let archive = machines.archive();
    for name in [
        "0/foo/__init__.py",
        "0/foo/sub/__init__.py",
        "2/foo/__init__.py",
        "2/renamed/__init__.py",
    ] {
        assert!(archive.contains_key(&format!("editable/{name}")), "{name}");
    }
    let report = machines.is_checked_there_as_here(&machines.path("target/app/.venv"));
    assert!(!report.contains("unresolved-import"), "{report}");
    assert_eq!(
        report.matches("Revealed type: `Foo`").count(),
        2,
        "{report}"
    );
    assert!(report.contains("Revealed type: `Inner`"), "{report}");
}

/// a link in a directory that holds the project is the first one there to where it leads, also where
/// another directory that is searched, whichever is first, has a link to the same
#[test]
fn a_link_in_a_directory_that_holds_the_project_is_followed_whatever_another_directory_links_to() {
    for libraries in ["before", "zlast"] {
        let (machines, _) = with_a_venv();
        machines.write("elsewhere/shared/__init__.py", "class Shared: ...\n");
        machines.write("target/tools/__init__.py", "");
        for at in [
            format!("{libraries}/first"),
            "target/tools/shared".to_owned(),
        ] {
            let at = machines.path(&at);
            fs::create_dir_all(at.parent().expect("a directory")).expect("a directory");
            link(machines.path("elsewhere/shared"), &at);
        }
        machines.write(
            "target/app/main.py",
            "from first import Shared\nfrom tools.shared import Shared as Tool\n\n\
             reveal_type(Shared())\nreveal_type(Tool())\n",
        );
        let python_path = std::env::join_paths([machines.path(libraries), machines.path("target")])
            .expect("directories");
        succeeds(&machines.export_searching(Path::new(&python_path)));
        machines.arrive();
        let report = check(
            &machines.path("editor/app"),
            &machines.path("editor/environment"),
        );
        assert_eq!(
            report.matches("Revealed type: `Shared`").count(),
            2,
            "{libraries}: {report}"
        );
    }
}

/// links in a source directory that lead back to where they are, or to each other, have an end
#[test]
fn links_of_a_source_directory_that_lead_back_into_it_have_an_end() {
    let (machines, packages) = with_a_venv();
    machines.write(&format!("{packages}/a.pth"), "{root}/target/checkout\n");
    let at = |path: &str| machines.path("target/checkout").join(path);
    machines.write("target/checkout/pkg/inner/module.py", "");
    link(".", &at("pkg/itself"));
    link("../..", &at("pkg/inner/up"));
    link(machines.path("target"), &at("above"));
    for package in ["left", "right"] {
        machines.write(&format!("target/checkout/{package}/module.py"), "");
    }
    for index in 0..10 {
        link("../right", &at(&format!("left/to{index}")));
        link("../left", &at(&format!("right/to{index}")));
    }

    let output = machines.export(&[]);
    succeeds(&output);
    let archive = machines.archive();
    let packed = |name: &str| archive.contains_key(&format!("editable/0/{name}"));
    assert!(packed("pkg/inner/module.py"));
    assert!(!packed("pkg/itself/"));
    assert!(!packed("pkg/inner/up/"));
    assert!(!packed("above/"));
    for index in 0..10 {
        assert!(packed(&format!("left/to{index}/module.py")));
        assert!(packed(&format!("right/to{index}/module.py")));
    }
    assert!(archive.len() < 150, "{}", archive.len());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("it is a link to a directory that holds it. 2 more are left out like it"),
        "{stderr}"
    );
}

/// a source directory above the project, `/` in the end, is as large as the machine, and a process
/// there has links to its root and to where it runs, for each of its threads too: each directory is
/// packed once, whatever leads there
#[test]
fn a_directory_that_holds_the_project_is_not_packed_for_each_link_back_into_it() {
    let entries = |processes: usize| {
        let (machines, _) = with_a_venv();
        machines.write("target/etc/shadow", "root:hash\n");
        machines.write("target/etc/module.py", "");
        machines.write("target/tools/helper.py", "class Helper: ...\n");
        machines.write("target/app/library.py", "value: int = 1\n");
        machines.write(
            "target/app/main.py",
            "from tools.helper import Helper\n\nreveal_type(Helper())\n",
        );
        let proc = machines.path("target/proc");
        let mut runs: Vec<PathBuf> = (0..processes)
            .flat_map(|process| {
                let process = proc.join(process.to_string());
                [process.join("task/1"), process]
            })
            .collect();
        runs.push(proc.join("self"));
        for run in &runs {
            fs::create_dir_all(run).expect("a directory");
            link(machines.path("target"), &run.join("root"));
            link(machines.path("target/app"), &run.join("cwd"));
        }
        // above what is searched too, as one of a container's that leads out of it
        link(&machines.root, &machines.path("target/outside"));
        link(
            machines.path("target/tools"),
            &machines.path("target/again"),
        );

        let output = machines.export_searching(&machines.path("target"));
        succeeds(&output);
        let archive = machines.archive();
        assert!(archive.contains_key("editable/0/etc/module.py"));
        assert!(!archive.keys().any(|name| name.contains("shadow")));
        // one line for all of them
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(
            stderr.contains("it leads into a directory that is looked into itself"),
            "{stderr}"
        );
        machines.arrive();
        let report = check(
            &machines.path("editor/app"),
            &machines.path("editor/environment"),
        );
        assert!(report.contains("Revealed type: `Helper`"), "{report}");
        archive.len()
    };
    let few = entries(1);
    assert_eq!(entries(40), few);
    assert!(few < 40, "{few}");
}

/// `/proc/self` leads to another directory in each run of by, which is no other environment
#[test]
fn a_link_into_a_directory_that_holds_the_project_does_not_change_the_environment() {
    let (machines, _) = with_a_venv();
    for process in ["12", "13"] {
        machines.write(&format!("target/proc/{process}/net/dev"), "");
    }
    let itself = machines.path("target/proc/self");
    link("12", &itself);
    succeeds(&machines.export_searching(&machines.path("target")));
    let description = machines.description();
    let fingerprint = description["fingerprint"].as_str().expect("a fingerprint");
    fs::remove_file(&itself).expect("a link");
    link("13", &itself);
    let output = machines
        .exporting(
            &machines.path("editor/environment").display().to_string(),
            &machines.map(),
        )
        .args(["--unless", fingerprint])
        .env("PYTHONPATH", machines.path("target"))
        .output()
        .expect("by runs");
    succeeds(&output);
    assert_eq!(machines.description()["changed"], false);
}

/// there is an end to looking for modules beside the project. it is the deepest of the directories
/// that are left out, and none of the project's
#[test]
fn a_directory_that_holds_the_project_is_looked_into_up_to_a_number_of_directories() {
    let (machines, _) = with_a_venv();
    machines.write("target/near/module.py", "");
    machines.write("target/app/a/b/c/d/e/module.py", "");
    for index in 0..150 {
        for inner in 0..150 {
            let directory = format!("target/z/many{index}/of{inner}");
            fs::create_dir_all(machines.path(&directory)).expect("a directory");
        }
    }
    machines.write("target/z/many149/of149/far/module.py", "");

    let output = machines.export_searching(&machines.path("target"));
    succeeds(&output);
    let archive = machines.archive();
    assert!(archive.contains_key("editable/0/near/module.py"));
    assert!(archive.contains_key("editable/0/app/a/b/c/d/e/module.py"));
    assert!(!archive.keys().any(|name| name.ends_with("far/module.py")));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("more than 20000 directories beside it"),
        "{stderr}"
    );
}

/// a directory that is searched itself is looked into before what is beside it, or what there is of
/// that would decide whether its modules are found
#[test]
fn a_source_directory_in_another_is_looked_into_first() {
    let (machines, packages) = with_a_venv();
    machines.write("target/repository/src/pkg/__init__.py", "");
    machines.write("target/repository/src/pkg/a/b/c.py", "");
    for index in 0..150 {
        for inner in 0..150 {
            let directory = format!("target/repository/node_modules/many{index}/of{inner}");
            fs::create_dir_all(machines.path(&directory)).expect("a directory");
        }
    }
    machines.write(
        &format!("{packages}/a.pth"),
        "{root}/target/repository\n{root}/target/repository/src\n",
    );
    let output = machines.export(&[]);
    succeeds(&output);
    assert!(
        machines
            .archive()
            .contains_key("editable/0/src/pkg/a/b/c.py")
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("holds more than 20000 directories"),
        "{stderr}"
    );
}

/// a resource can be by way of a link that no import goes through, whose leading elsewhere is
/// another environment
#[test]
fn a_link_on_the_way_to_a_resource_is_part_of_the_environment() {
    let (machines, packages) = with_a_venv();
    machines.write(&format!("{packages}/a.pth"), "{root}/target/checkout\n");
    machines.write(
        "target/checkout/colors.by",
        "import \"my-data/colors.json\" as colors\n",
    );
    let at = machines.path("target/checkout/my-data");
    let modified = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1);
    for (version, red) in [("one", 1), ("two", 2)] {
        let name = format!("target/{version}/colors.json");
        machines.write(&name, &format!(r#"{{"red": {red}}}"#));
        fs::File::options()
            .append(true)
            .open(machines.path(&name))
            .and_then(|file| file.set_modified(modified))
            .expect("a time");
    }
    link("../one", &at);
    let (_, first) = machines.is_another_than("none");
    fs::remove_file(&at).expect("a link");
    link("../two", &at);
    assert!(machines.is_another_than(&first).0);
}

/// a package linked into the packages, as an editable install of some tools is, is one of them and
/// packed whole, but for what is hidden in the repository it is in
#[test]
fn what_is_hidden_behind_a_link_among_the_packages_is_not_packed() {
    let (machines, packages) = with_a_venv();
    machines.write("target/checkout/pkg/__init__.py", "");
    machines.write("target/checkout/pkg/.env", "KEY=1");
    machines.write("target/checkout/pkg/.by-manifest", "");
    link(
        machines.path("target/checkout/pkg"),
        &machines.path(packages).join("pkg"),
    );
    machines.write(&format!("{packages}/copied/.version"), "1");
    link(
        machines.path("target/checkout/pkg/.env"),
        &machines.path(packages).join("copied/.env"),
    );
    succeeds(&machines.export(&[]));
    let archive = machines.archive();
    let packed = |name: &str| archive.contains_key(&format!("lib/python3.13/site-packages/{name}"));
    assert!(packed("copied/.version"));
    assert!(!packed("copied/.env"));
    assert!(packed("pkg/__init__.py"));
    assert!(packed("pkg/.by-manifest"));
    assert!(!packed("pkg/.env"));
}

/// a line that names a directory is read without the space at its end, so one whose name has one is
/// packed under another, also where it is in a directory that is packed or mapped itself
#[test]
fn a_directory_whose_name_ends_in_a_space_is_found_on_the_editor_s_machine_too() {
    let (machines, _) = with_a_venv();
    machines.write("target/tools/lib /outside.py", "");
    machines.write("target/tools/tool.py", "");
    machines.write("target/app/lib /inside.py", "");
    machines.write(
        "target/app/main.py",
        "import inside\nimport outside\nimport tool\n",
    );
    let python_path = ["target/tools", "target/tools/lib ", "target/app/lib "]
        .map(|directory| machines.path(directory));
    let python_path = std::env::join_paths(python_path).expect("directories");
    succeeds(&machines.export_searching(Path::new(&python_path)));
    machines.arrive();
    let report = check(
        &machines.path("editor/app"),
        &machines.path("editor/environment"),
    );
    assert!(!report.contains("Cannot resolve"), "{report}");
}

/// a link among installed packages to a directory above them would have all of it packed as theirs
#[test]
fn a_link_from_the_packages_to_what_holds_them_is_not_followed() {
    let (machines, packages) = with_a_venv();
    machines.write("target/etc/shadow", "root:hash\n");
    link(machines.path("target"), &machines.path(packages).join("up"));
    let output = machines.export(&[]);
    succeeds(&output);
    let archive = machines.archive();
    assert!(!archive.keys().any(|name| name.contains("/up/")));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("up` is left out of the environment: it is a link"),
        "{stderr}"
    );
}

/// the templates and static files of an app that is installed from its source are looked up by the
/// checker as an import is, and packed with it: whole, as an image is served. what else is there is
/// not, and what is too large to be one is said to be left out
#[test]
fn the_templates_of_an_app_are_found_on_the_editor_s_machine_too() {
    let (machines, packages) = with_a_shop();
    let shop = "target/checkouts/one/shop";
    // of the settings a project has for each place it runs, any can be the ones
    machines.write(
        "target/app/project/dev.py",
        "from project.settings import *\n\nINSTALLED_APPS = [\"shop\", \"extra\"]\nTEMPLATES = TEMPLATES\n",
    );
    let image = "\x7fPNG\r\n\0\0image";
    for (path, text) in [
        ("__init__.py", ""),
        ("templates/shop/base.html", "<a>"),
        ("templates/shop/.env", "KEY=1"),
        ("templates/.git/config", "KEY=1"),
        ("static/shop/logo.png", image),
        (".env", "KEY=1"),
        ("notes.html", "<a>"),
        ("../.gitignore", "ignored.html\n"),
        ("templates/shop/ignored.html", "<a>"),
        ("../shared/linked.html", "<a>"),
        ("../extra/__init__.py", ""),
        ("../extra/templates/shop/extra.html", "<a>"),
    ] {
        machines.write(&format!("{shop}/{path}"), text);
    }
    link(
        "../../../shared",
        &machines.path(shop).join("templates/shop/more"),
    );
    link(
        "../../../shared/linked.html",
        &machines.path(shop).join("templates/shop/linked.html"),
    );
    // as an installation that is replaced whole has it
    link("one", &machines.path("target/checkouts/current"));
    machines.write(
        &format!("{packages}/shop.pth"),
        "{root}/target/checkouts/current\n",
    );
    let large = machines.path("target/checkouts/one/shop/static/shop/film.mp4");
    fs::File::create(large)
        .and_then(|file| file.set_len(17 * 1024 * 1024))
        .expect("a file");

    let output = machines.export(&[]);
    succeeds(&output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(
        stderr.contains("film.mp4` is left out of the environment: it is larger than 16 MB"),
        "{stderr}"
    );
    let archive = machines.archive();
    let files: Vec<&str> = archive
        .iter()
        .filter(|(_, content)| content.is_some())
        .filter_map(|(name, _)| name.strip_prefix("editable/0/shop/"))
        .collect();
    assert_eq!(
        files,
        [
            "__init__.py",
            "static/shop/logo.png",
            "templates/shop/base.html",
            "templates/shop/ignored.html",
            "templates/shop/linked.html",
            "templates/shop/more/linked.html",
        ]
    );
    assert_eq!(
        machines.archived("editable/0/shop/static/shop/logo.png"),
        image
    );
    let report = machines.is_checked_there_as_here(&machines.path("target/app/.venv"));
    assert!(
        report.contains("no template named `shop/gone.html`"),
        "{report}"
    );
    assert_eq!(report.matches("unresolved-template").count(), 1, "{report}");
}

/// the directory of packages of the python a venv is made of can be named by a `.pth`, and is a
/// source directory then: it is not packed as part of the standard library it is below
#[test]
fn the_templates_of_an_app_beside_the_standard_library_are_found_there_too() {
    let (machines, packages) = with_a_shop();
    let shop = "target/base/lib/python3.13/site-packages/shop";
    machines.write(&format!("{shop}/__init__.py"), "");
    machines.write(&format!("{shop}/templates/shop/base.html"), "<a>");
    machines.write(
        &format!("{packages}/base.pth"),
        "{root}/target/base/lib/python3.13/site-packages\n",
    );
    succeeds(&machines.export(&[]));
    let report = machines.is_checked_there_as_here(&machines.path("target/app/.venv"));
    assert!(report.contains("shop/gone.html"), "{report}");
    assert!(!report.contains("shop/base.html"), "{report}");
}

/// what is hidden is what is below the directory the app is searched for in, wherever that is itself
#[test]
fn the_templates_of_an_app_below_a_hidden_directory_are_found_there_too() {
    let (machines, packages) = with_a_shop();
    let source = "target/me/.sources";
    machines.write(&format!("{source}/shop/__init__.py"), "");
    machines.write(&format!("{source}/shop/templates/shop/base.html"), "<a>");
    machines.write(&format!("{source}/shop/templates/shop/.env"), "KEY=1");
    machines.write(
        &format!("{packages}/shop.pth"),
        "{root}/target/me/.sources\n",
    );
    let output = machines.export_searching(&machines.path("target"));
    succeeds(&output);
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    let archive = machines.archive();
    assert!(!archive.keys().any(|name| name.ends_with("/.env")));
    machines.arrive();
    let report = check(
        &machines.path("editor/app"),
        &machines.path("editor/environment"),
    );
    assert!(
        report.contains("no template named `shop/gone.html`"),
        "{report}"
    );
    assert!(!report.contains("shop/base.html"), "{report}");
}

/// [`with_a_venv`] whose project is of django, installs the app `shop` and renders two templates of
/// it, `shop/base.html` and `shop/gone.html`
fn with_a_shop() -> (Machines, &'static str) {
    let (machines, packages) = with_a_venv();
    machines.write("target/app/manage.py", MANAGE);
    machines.write("target/app/project/__init__.py", "");
    machines.write("target/app/project/settings.py", SETTINGS);
    machines.write("target/app/views.py", VIEWS);
    machines.write(&format!("{packages}/django/__init__.py"), "");
    machines.write(
        &format!("{packages}/django/shortcuts.py"),
        "def render(request, template_name, context=None): ...\n",
    );
    (machines, packages)
}

const MANAGE: &str = r#"import os

os.environ.setdefault("DJANGO_SETTINGS_MODULE", "project.settings")
"#;

// a directory the settings name is looked for where they say on the editor's machine too, so what one
// with more in it than static files holds is not packed for them
const SETTINGS: &str = r#"from pathlib import Path

BASE_DIR = Path(__file__).resolve().parent.parent
INSTALLED_APPS = ["shop"]
STATICFILES_DIRS = [BASE_DIR.parent / "checkouts" / "one"]
TEMPLATES = [
    {
        "BACKEND": "django.template.backends.django.DjangoTemplates",
        "DIRS": [],
        "APP_DIRS": True,
    }
]
"#;

const VIEWS: &str = r#"from django.shortcuts import render


def page(request):
    return render(request, "shop/base.html")


def others(request):
    render(request, "shop/ignored.html")
    render(request, "shop/linked.html")
    render(request, "shop/more/linked.html")
    render(request, "shop/extra.html")


def gone(request):
    return render(request, "shop/gone.html")
"#;

/// the archive is the source of what the project imports: what is made to hold it lets no other user
/// in, what was there is as it was, and the file can be read by whoever is let in, as an editor is
/// from outside a container
#[test]
fn a_directory_that_is_made_for_the_archive_is_its_owner_s_alone() {
    let (machines, _) = with_a_venv();
    let mode = |path: &str| {
        let metadata = fs::metadata(machines.path(path)).expect("a file");
        metadata.permissions().mode() & 0o777
    };
    let export = |out: &str| {
        // the umask is the one most systems have, whatever runs the tests
        let output = without_user_configuration(&mut Command::new("/bin/sh"))
            .args(["-c", r#"umask 022; exec "$0" "$@""#])
            .arg(by_executable())
            .args(["export-environment", "--installed-at", "/env", "--out"])
            .arg(machines.path(out))
            .current_dir(machines.path("target/app"))
            .env(EnvVars::BY_NO_PROJECT_SERVER, "1")
            .env_remove("PYTHONPATH")
            .env_remove("VIRTUAL_ENV")
            .env_remove("CONDA_PREFIX")
            .output()
            .expect("by runs");
        succeeds(&output);
    };
    export("made/for/it");
    for made in ["made", "made/for", "made/for/it"] {
        assert_eq!(mode(made), 0o700, "{made}");
    }

    let shared = machines.path("shared");
    fs::create_dir(&shared).expect("a directory");
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).expect("a permission");
    export("shared");
    assert_eq!(mode("shared"), 0o755);
    for file in ["shared/environment.zip", "shared/environment.json"] {
        assert_eq!(mode(file), 0o644, "{file}");
    }
}

/// a file is packed as it is read, and not read whole first: a package can come with one of any size
#[test]
fn a_large_file_is_not_held_in_memory() {
    let (machines, packages) = with_a_venv();
    let most_memory = || {
        let mut child = machines
            .exporting("/env", "/a=/b")
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("by runs");
        let mut status = 0;
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: both pointers are to live locals, and a `rusage` is valid when it is zeroed
        #[expect(unsafe_code)]
        let (waited, usage) = unsafe {
            let id = libc::pid_t::try_from(child.id()).expect("a process id");
            let waited = libc::wait4(id, &raw mut status, 0, usage.as_mut_ptr());
            (waited, usage.assume_init())
        };
        assert!(waited > 0);
        assert_eq!(status, 0);
        // the process has been waited for: this only has the standard library know of it
        let _ = child.wait();
        // which linux says in kilobytes, and macos in bytes
        let unit = if cfg!(target_os = "linux") { 1024 } else { 1 };
        u64::try_from(usage.ru_maxrss).expect("a size") * unit
    };
    let without = most_memory();
    let size = 64 * 1024 * 1024;
    let line = "a line of text\n".repeat(64 * 1024);
    let mut text =
        fs::File::create(machines.path(&format!("{packages}/data.txt"))).expect("a file");
    let mut written = 0;
    while written < size {
        std::io::Write::write_all(&mut text, line.as_bytes()).expect("a file");
        written += line.len() as u64;
    }
    drop(text);
    let with = most_memory();
    assert!(with < without + size / 2, "{with} and {without}");
    let archive = fs::metadata(machines.path("out/environment.zip")).expect("an archive");
    assert!(archive.len() > 0);
}

/// what cannot be read or unpacked is left out, and said
#[cfg(target_os = "linux")]
#[test]
fn names_that_would_be_one_file_are_not_unpacked_over_each_other() {
    let (machines, packages) = with_a_venv();
    machines.write(&format!("{packages}/Same.py"), "first = 1\n");
    machines.write(&format!("{packages}/same.py"), "second = 1\n");
    machines.write(&format!("{packages}/..\\up.py"), "");
    // the one left out is named by a `.pth`, and so is packed by itself
    machines.write(&format!("{packages}/Pkg/first.py"), "");
    machines.write(&format!("{packages}/pkg/second.py"), "");
    machines.write(&format!("{packages}/a.pth"), "pkg\n");
    let output = machines.export(&[]);
    succeeds(&output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("same.py` is left out"), "{stderr}");
    assert!(stderr.contains("backslash"), "{stderr}");
    assert_eq!(
        machines.archived("lib/python3.13/site-packages/Same.py"),
        "first = 1\n"
    );
    let archive = machines.archive();
    assert!(!archive.contains_key("lib/python3.13/site-packages/same.py"));
    assert!(!archive.keys().any(|name| name.contains("up.py")));
    assert_eq!(
        machines.archived("lib/python3.13/site-packages/a.pth"),
        format!(
            "{}/editable/0\n",
            machines.path("editor/environment").display()
        )
    );
    assert!(archive.contains_key("editable/0/second.py"));
}

/// an editor on windows is sent an environment laid out as one is there, with its own paths
#[test]
fn an_environment_for_windows_is_laid_out_as_one_is_there() {
    let (machines, packages) = with_a_venv();
    machines.write("target/outer/é/outer.py", "");
    machines.write(
        &format!("{packages}/a.pth"),
        "{root}/target/app/src\n{root}/target/outer\n",
    );
    machines.write(&format!("{packages}/_by_editable_b.py"), "");
    machines.write(
        &format!("{packages}/b.pth"),
        "import _by_editable_b; _by_editable_b.install(\"{root}/target/app/build\")\n",
    );
    let map = format!("{}=C:/me/\u{e9}", machines.path("target/app").display());
    succeeds(&machines.export_to(r"C:\me\env", &map, &[]));

    assert_eq!(
        machines.archived("pyvenv.cfg"),
        "home = C:\\me\\env\\python\ninclude-system-site-packages = false\nversion = 3.13\n"
    );
    assert_eq!(
        machines.archived("Lib/site-packages/a.pth"),
        "C:\\me\\\u{e9}\\src\nC:\\me\\env\\editable\\0\n"
    );
    assert_eq!(
        machines.archived("Lib/site-packages/b.pth"),
        "import _by_editable_b; _by_editable_b.install(\"C:\\\\me\\\\\\U000000e9\\\\build\")\n"
    );
    let archive = machines.archive();
    assert!(archive.contains_key("python/Lib/os.py"));
    assert!(archive.contains_key("editable/0/\u{e9}/outer.py"));

    // a path of the one system beside one of the other
    let map = format!("{}=/home/me/app", machines.path("target/app").display());
    let output = machines.export_to(r"C:\me\env", &map, &[]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("different systems"), "{stderr}");
}

/// what cannot be done is refused, and leaves nothing behind
#[test]
fn an_environment_that_cannot_be_packed_is_refused() {
    let (machines, _) = with_a_venv();
    for (installed_at, map, extra, reason) in [
        ("env", "/a=/b", None, "`env` is not an absolute path"),
        ("/env", "/a", None, "not of the form `FROM=TO`"),
        ("/env", "a=/b", None, "`a` is not an absolute path"),
        ("/env", "/a=b", None, "`b` is not an absolute path"),
        (
            "/env",
            "/a=/b",
            Some(["--map", "/a=/c"]),
            "both that `/b` holds its files and that `/c` does",
        ),
        (
            "/env",
            "/a=/b",
            Some(["--python", "/gone/python"]),
            "could not ask `/gone/python`",
        ),
    ] {
        let extra = extra.as_ref().map_or(&[][..], |extra| &extra[..]);
        let output = machines.export_to(installed_at, map, extra);
        assert!(!output.status.success(), "{reason}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{reason}: {stderr}");
        assert_eq!(
            fs::read_dir(machines.path("out"))
                .expect("a directory")
                .count(),
            0,
            "{reason}"
        );
    }
}

/// an editor maps what it has copies of, some of which this machine can be without. it is said, since
/// a directory that is mistyped is one of those
#[test]
fn a_mapped_directory_that_is_not_there_is_said_to_be_missing() {
    let (machines, _) = with_a_venv();
    let output = machines.export(&["--map", "/gone=/elsewhere"]);
    succeeds(&output);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("`--map` names `/gone`, where"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

/// the source of an install made inside an environment is that environment's, conda's too, which the
/// editor's copy of the directory they are in is without
#[test]
fn what_is_in_an_environment_inside_a_mapped_directory_is_packed() {
    let machines = Machines::new();
    let packages = "target/app/envs/dev/lib/python3.13/site-packages";
    machines.interpreter("target/app/envs/dev");
    machines.write("target/app/envs/dev/conda-meta/history", "");
    machines.write("target/app/envs/dev/lib/python3.13/os.py", "");
    machines.write("target/app/envs/dev/src/checkout/checkout.py", "");
    machines.write(
        &format!("{packages}/a.pth"),
        "{root}/target/app/envs/dev/src/checkout\n",
    );
    let python = machines.path("target/app/envs/dev").display().to_string();
    succeeds(&machines.export(&["--python", &python]));
    assert!(machines.archive().contains_key("editable/0/checkout.py"));
}

/// a prefix with a python for each of several versions and none that is its own is refused, naming
/// them, rather than run on the one its directory happens to list first
#[test]
fn an_environment_of_several_pythons_is_asked_which_one_is_meant() {
    let machines = Machines::new();
    for name in ["python3.13", "python3.14"] {
        machines.interpreter_called(name, "target/usr");
        machines.write(&format!("target/usr/lib/{name}/site-packages/a.py"), "");
    }
    let python = machines.path("target/usr").display().to_string();
    let output = machines.export(&["--python", &python]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "one of which has to be named: `{python}/bin/python3.13`, `{python}/bin/python3.14`"
        )),
        "{stderr}"
    );
}

/// and one python under two names is one, whether the second is a link of either kind
#[test]
fn a_python_with_two_names_is_not_two() {
    let machines = Machines::new();
    machines.interpreter_called("python3.13", "target/usr");
    machines.write("target/usr/lib/python3.13/site-packages/a.py", "");
    let at = |name: &str| machines.path("target/usr/bin").join(name);
    let python = machines.path("target/usr").display().to_string();
    for is_hard in [true, false] {
        if is_hard {
            fs::hard_link(at("python3.13"), at("python3.13t")).expect("a link");
        } else {
            fs::remove_file(at("python3.13t")).expect("a link");
            link("python3.13", &at("python3.13t"));
        }
        succeeds(&machines.export(&["--python", &python]));
        assert_eq!(
            machines.description()["python"].as_str().map(PathBuf::from),
            Some(at("python3.13"))
        );
    }
}

/// a module of the project's that is called what one of the standard library is does not come
/// between `by` and what it asks the interpreter
#[test]
fn a_project_that_has_a_module_of_the_standard_library_s_name_is_packed() {
    let machines = Machines::new();
    machines.write("target/app/json.py", "raise RuntimeError\n");
    let python = std::env::var("PYTHON").unwrap_or_else(|_| "python3".to_owned());
    succeeds(&machines.export(&["--python", &python]));
}

/// an unpacked environment has no interpreter, and nothing that would run one takes another in its
/// place: the packages it would answer for are not the project's
#[test]
fn nothing_else_stands_in_for_the_interpreter_an_unpacked_environment_lacks() {
    let (machines, _) = with_a_venv();
    machines.write(
        "target/app/main.by",
        "import installed\n\ntype def Same[T] -> type[int]:\n    return T\n\n\n\
         def f(a: Same[int]):\n    reveal_type(a)\n    reveal_type(installed.value)\n",
    );
    succeeds(&machines.export(&[]));
    machines.arrive();
    let (app, environment) = (
        machines.path("editor/app"),
        machines.path("editor/environment"),
    );

    let report = check(&app, &environment);
    let unevaluated = format!(
        "`Same` could not be evaluated: the project's python environment, `{}`, holds no python \
         interpreter",
        environment.display()
    );
    assert!(report.contains(&unevaluated), "{report}");
    assert!(report.contains("Revealed type: `int`"), "{report}");

    // named for the run, by its name alone too, activated, and beside the project
    link(&environment, &app.join(".venv"));
    link(&environment, &app.join("python3"));
    let mut named = by(&app);
    named.args(["run", "main", "--python"]).arg(&environment);
    let mut by_name = by(&app);
    by_name.args(["run", "main", "--python", "python3"]);
    let mut activated = by(&app);
    activated
        .args(["run", "main"])
        .env("VIRTUAL_ENV", &environment);
    let mut beside = by(&app);
    beside.args(["run", "main"]);
    for mut command in [named, by_name, activated, beside] {
        // another python there is, which `PYTHON` names
        let output = command.env("PYTHON", "python3").output().expect("by runs");
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("holds no python interpreter"), "{stderr}");
    }

    let collected = machines.path("collected.json");
    let output = by(&app)
        .arg("collect-tests")
        .arg("--out")
        .arg(&collected)
        .arg("--python")
        .arg(&environment)
        .output()
        .expect("by runs");
    succeeds(&output);
    let collected: Value =
        serde_json::from_str(&fs::read_to_string(collected).expect("an answer")).expect("json");
    let reason = collected["unavailable"].as_str().unwrap_or_default();
    assert!(
        reason.contains("holds no python interpreter"),
        "{collected}"
    );
}
