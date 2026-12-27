<!-- WARNING: This file is auto-generated (cargo dev generate-all). Edit the doc comments in 'crates/ty/src/args.rs' if you want to change anything here. -->

# CLI Reference

## by

the basedpython toolchain: a type checker, transpiler, linter and formatter for basedpython and python

<h3 class="cli-reference">Usage</h3>

```
by <COMMAND>
```

<h3 class="cli-reference">Commands</h3>

<dl class="cli-reference"><dt><a href="#by-check"><code>by check</code></a></dt><dd><p>Check a project for type errors</p></dd>
<dt><a href="#by-lint"><code>by lint</code></a></dt><dd><p>Lint files, and fix what can be fixed with <code>--fix</code></p></dd>
<dt><a href="#by-format"><code>by format</code></a></dt><dd><p>Format files</p></dd>
<dt><a href="#by-server"><code>by server</code></a></dt><dd><p>Start the language server</p></dd>
<dt><a href="#by-ruff"><code>by ruff</code></a></dt><dd><p>Run ruff's own command line, as <code>by ruff check</code> or <code>by ruff format</code></p></dd>
<dt><a href="#by-ty"><code>by ty</code></a></dt><dd><p>Run ty's own command line, as <code>by ty check</code>, with ty's own defaults</p></dd>
<dt><a href="#by-version"><code>by version</code></a></dt><dd><p>Display by's version</p></dd>
<dt><a href="#by-explain"><code>by explain</code></a></dt><dd><p>Explain the rules of <code>by check</code> and <code>by lint</code></p></dd>
<dt><a href="#by-run"><code>by run</code></a></dt><dd><p>Transpile and run a module with <code>python -m &lt;module&gt;</code></p></dd>
<dt><a href="#by-repl"><code>by repl</code></a></dt><dd><p>start an interactive session in basedpython</p></dd>
<dt><a href="#by-init"><code>by init</code></a></dt><dd><p>Start a new project</p></dd>
<dt><a href="#by-build"><code>by build</code></a></dt><dd><p>Build the project as python</p></dd>
<dt><a href="#by-restage"><code>by restage</code></a></dt><dd><p>Recompute the slots of a set of edited files in a build tree that already exists</p></dd>
<dt><a href="#by-compile"><code>by compile</code></a></dt><dd><p>Compile .by and .py files to native CPython extension modules</p></dd>
<dt><a href="#by-merge-driver"><code>by merge-driver</code></a></dt><dd><p>Merge a file as git's merge driver, which <code>by init --git-merge</code> sets up</p></dd>
<dt><a href="#by-generate-api-file"><code>by generate-api-file</code></a></dt><dd><p>Generate an api lockfile (<code>api.lock</code>) summarising the public type-level surface of the project</p></dd>
<dt><a href="#by-transpile"><code>by transpile</code></a></dt><dd><p>Transpile a file to stdout, or a whole directory in place (reads stdin if no path given)</p></dd>
<dt><a href="#by-help"><code>by help</code></a></dt><dd><p>Print this message or the help of the given subcommand(s)</p></dd>
</dl>

## by check

Check a project for type errors

<h3 class="cli-reference">Usage</h3>

```
by check [OPTIONS] [PATH]...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-check--paths"><a href="#by-check--paths"><code>PATHS</code></a></dt><dd><p>List of files or directories to check [default: the project root]</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-check--add-ignore"><a href="#by-check--add-ignore"><code>--add-ignore</code></a></dt><dd><p>Adds <code>ty: ignore</code> comments to suppress all rule diagnostics</p>
</dd><dt id="by-check--baseline"><a href="#by-check--baseline"><code>--baseline</code></a> <i>path</i></dt><dd><p>Path to a JSON diagnostic baseline (preview)</p>
</dd><dt id="by-check--color"><a href="#by-check--color"><code>--color</code></a> <i>when</i></dt><dd><p>Control when colored output is used</p>
<p>Possible values:</p>
<ul>
<li><code>auto</code>:  Use color when writing to a terminal, unless overridden by the environment</li>
<li><code>always</code>:  Always display colors</li>
<li><code>never</code>:  Never display colors</li>
</ul></dd><dt id="by-check--config"><a href="#by-check--config"><code>--config</code></a>, <code>-c</code> <i>config-option</i></dt><dd><p>A TOML <code>&lt;KEY&gt; = &lt;VALUE&gt;</code> pair (such as you might find in a <code>ty.toml</code> configuration file)
overriding a specific configuration option.</p>
<p>Overrides of individual settings using this option always take precedence
over all configuration files.</p>
</dd><dt id="by-check--config-file"><a href="#by-check--config-file"><code>--config-file</code></a> <i>path</i></dt><dd><p>The path to a <code>basedpython.toml</code> or <code>ty.toml</code> file to use for configuration.</p>
<p>While ty configuration can be included in a <code>pyproject.toml</code> file, it is not allowed in this context.</p>
<p>May also be set with the <code>TY_CONFIG_FILE</code> environment variable.</p></dd><dt id="by-check--error"><a href="#by-check--error"><code>--error</code></a> <i>rule</i></dt><dd><p>Treat the given rule as having severity 'error'. Can be specified multiple times. Use 'all' to apply to all rules.</p>
</dd><dt id="by-check--error-on-warning"><a href="#by-check--error-on-warning"><code>--error-on-warning</code></a></dt><dd><p>Use exit code 1 if there are any warning-level diagnostics.</p>
<p>Cannot be used in combination with <code>--exit-zero</code> or <code>--exit-zero-on-warning</code>.</p>
</dd><dt id="by-check--exclude"><a href="#by-check--exclude"><code>--exclude</code></a> <i>exclude</i></dt><dd><p>Glob patterns for files and directories to exclude from type checking.</p>
<p>The syntax is inspired by <code>.gitignore</code>. Relative patterns start at the current working directory, so <code>tests/</code> matches <code>./tests/</code> and <code>**/tests/</code> matches at any depth. A leading <code>/</code>, as in <code>/tests/</code>, denotes an absolute path.</p>
</dd><dt id="by-check--exclude-scripts"><a href="#by-check--exclude-scripts"><code>--exclude-scripts</code></a></dt><dd><p>Exclude files containing PEP 723 inline script metadata. ty checks scripts passed explicitly on the command line unless you use <code>--force-exclude</code>. Use <code>--include-scripts</code> to disable</p>
</dd><dt id="by-check--exit-zero"><a href="#by-check--exit-zero"><code>--exit-zero</code></a></dt><dd><p>Always use exit code 0, even when there are error-level diagnostics.</p>
<p>Cannot be used in combination with <code>--error-on-warning</code>.</p>
</dd><dt id="by-check--exit-zero-on-warning"><a href="#by-check--exit-zero-on-warning"><code>--exit-zero-on-warning</code></a></dt><dd><p>Use exit code 0 if there are no error-level diagnostics.</p>
<p>Cannot be used in combination with <code>--error-on-warning</code>.</p>
</dd><dt id="by-check--extra-search-path"><a href="#by-check--extra-search-path"><code>--extra-search-path</code></a> <i>path</i></dt><dd><p>Additional path to use as a module-resolution source (can be passed multiple times).</p>
<p>This is an advanced option that should usually only be used for first-party or third-party modules that are not installed into your Python environment in a conventional way. Use <code>--python</code> to point ty to your Python environment if it is in an unusual location.</p>
</dd><dt id="by-check--fix"><a href="#by-check--fix"><code>--fix</code></a></dt><dd><p>Apply fixes to resolve errors</p>
</dd><dt id="by-check--force-exclude"><a href="#by-check--force-exclude"><code>--force-exclude</code></a></dt><dd><p>Enforce exclusions, even for paths passed to ty directly on the command-line. Use <code>--no-force-exclude</code> to disable</p>
</dd><dt id="by-check--help"><a href="#by-check--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-check--ignore"><a href="#by-check--ignore"><code>--ignore</code></a> <i>rule</i></dt><dd><p>Disables the rule. Can be specified multiple times. Use 'all' to apply to all rules.</p>
</dd><dt id="by-check--no-progress"><a href="#by-check--no-progress"><code>--no-progress</code></a></dt><dd><p>Hide all progress outputs.</p>
<p>For example, spinners or progress bars.</p>
</dd><dt id="by-check--no-server"><a href="#by-check--no-server"><code>--no-server</code></a></dt><dd><p>Check the project from scratch instead of asking a running language server.</p>
<p>A server holding this project has already parsed and inferred it, and answers a check out of that in a fraction of the time. It only answers when the two agree about the configuration and there is nothing unsaved, so this is a way to rule the server out rather than a way to get a different answer.</p>
<p><code>BY_NO_PROJECT_SERVER</code> does the same, and also stops a server from listening.</p>
</dd><dt id="by-check--output-format"><a href="#by-check--output-format"><code>--output-format</code></a> <i>output-format</i></dt><dd><p>The format to use for printing diagnostic messages</p>
<p>May also be set with the <code>TY_OUTPUT_FORMAT</code> environment variable.</p><p>Possible values:</p>
<ul>
<li><code>full</code>:  Print diagnostics verbosely, with context and helpful hints (default)</li>
<li><code>concise</code>:  Print diagnostics concisely, one per line</li>
<li><code>gitlab</code>:  Print diagnostics in the JSON format expected by GitLab Code Quality reports</li>
<li><code>github</code>:  Print diagnostics in the format used by GitHub Actions workflow error annotations</li>
<li><code>junit</code>:  Print diagnostics as a JUnit-style XML report</li>
<li><code>sarif</code>:  Print diagnostics as a SARIF report</li>
</ul></dd><dt id="by-check--project"><a href="#by-check--project"><code>--project</code></a> <i>project</i></dt><dd><p>Run the command within the given project directory.</p>
<p><code>pyproject.toml</code> and <code>ty.toml</code> files will be discovered by walking up the directory tree from the given project directory; once one is found, it is assumed to be the project root. If a project root is discovered and a virtual environment exists at <code>&lt;project_root&gt;/.venv</code>, it may be selected as the Python environment for the project.</p>
<p>Other command-line arguments (such as relative paths) will be resolved relative to the current working directory.</p>
</dd><dt id="by-check--python"><a href="#by-check--python"><code>--python</code></a>, <code>--venv</code> <i>path</i></dt><dd><p>Path to your project's Python environment or interpreter.</p>
<p>ty uses your Python environment to resolve third-party imports in your code.</p>
<p>This can be a path to:</p>
<ul>
<li>A Python interpreter, e.g. <code>.venv/bin/python3</code> - A virtual environment directory, e.g. <code>.venv</code> - A system Python <a href="https://docs.python.org/3/library/sys.html#sys.prefix"><code>sys.prefix</code></a> directory, e.g. <code>/usr</code></li>
</ul>
<p>If you're using a project management tool such as uv or you have an activated Conda or virtual environment, you should not generally need to specify this option.</p>

</dd><dt id="by-check--python-platform"><a href="#by-check--python-platform"><code>--python-platform</code></a>, <code>--platform</code> <i>platform</i></dt><dd><p>Target platform to assume when resolving types.</p>
<p>This is used to specialize the type of <code>sys.platform</code> and will affect the visibility of platform-specific functions and attributes. If the value is set to <code>all</code>, no assumptions are made about the target platform. If unspecified, the current system's platform will be used.</p>
</dd><dt id="by-check--python-version"><a href="#by-check--python-version"><code>--python-version</code></a>, <code>--target-version</code> <i>version</i></dt><dd><p>Python version to assume when resolving types.</p>
<p>The Python version affects allowed syntax, type definitions of the standard library, and type definitions of first- and third-party modules that are conditional on the Python version.</p>
<p>If a version is not specified on the command line or in a configuration file, ty will try the following techniques in order of preference to determine a value: 1. Check for the <code>project.requires-python</code> setting in a <code>pyproject.toml</code> file and use the minimum version from the specified range 2. Try to infer the version from the configured or automatically discovered Python environment. This will often be either a project-local <code>.venv</code> or a system interpreter on <code>PATH</code>. 3. Fall back to the latest stable Python version supported by ty (see <code>ty check --help</code> output)</p>
<p>Possible values:</p>
<ul>
<li><code>3.7</code></li>
<li><code>3.8</code></li>
<li><code>3.9</code></li>
<li><code>3.10</code></li>
<li><code>3.11</code></li>
<li><code>3.12</code></li>
<li><code>3.13</code></li>
<li><code>3.14</code></li>
<li><code>3.15</code></li>
</ul></dd><dt id="by-check--quiet"><a href="#by-check--quiet"><code>--quiet</code></a>, <code>-q</code></dt><dd><p>Use quiet output (or <code>-qq</code> for silent output)</p>
</dd><dt id="by-check--respect-ignore-files"><a href="#by-check--respect-ignore-files"><code>--respect-ignore-files</code></a></dt><dd><p>Respect file exclusions via <code>.gitignore</code> and other standard ignore files. Use <code>--no-respect-ignore-files</code> to disable</p>
</dd><dt id="by-check--source-root"><a href="#by-check--source-root"><code>--source-root</code></a> <i>dir</i></dt><dd><p>a directory to resolve the project's modules from as one of its own, after the module roots its configuration or its layout gives: a source root, as an editor marks one. repeatable</p>
<p>a relative path is taken from the working directory, a directory that is already a module root keeps its place, and a path that is no directory is skipped with a warning. a root inside the project is laid out with it, so a program <code>by run</code> runs has it on its <code>PYTHONPATH</code> after the project's module roots. one outside it is not, and an import from it is reported as <code>shadowed-first-party-module</code>, or in <code>by repl</code>, which leaves it out, as unresolved. a wheel and the project's <code>api.lock</code> hold only what its own module roots do</p>
</dd><dt id="by-check--type-checking-preset"><a href="#by-check--type-checking-preset"><code>--type-checking-preset</code></a> <i>preset</i></dt><dd><p>The defaults that rules and analysis settings start from.</p>
<p><code>strict</code> enables every diagnostic and every analysis option that buys soundness. <code>ty-compatible</code> uses ty's own defaults instead, leaving basedpython's diagnostics and analysis options off, so that a project reports what ty itself would report.</p>
<p>Possible values:</p>
<ul>
<li><code>strict</code>:  Enable every diagnostic, and every analysis option that buys soundness (default)</li>
<li><code>ty-compatible</code>:  Use ty's own defaults, leaving basedpython's diagnostics and analysis options off</li>
</ul></dd><dt id="by-check--typeshed"><a href="#by-check--typeshed"><code>--typeshed</code></a>, <code>--custom-typeshed-dir</code> <i>path</i></dt><dd><p>Custom directory to use for stdlib typeshed stubs</p>
</dd><dt id="by-check--update-baseline"><a href="#by-check--update-baseline"><code>--update-baseline</code></a></dt><dd><p>Create or update the configured diagnostic baseline (preview)</p>
</dd><dt id="by-check--verbose"><a href="#by-check--verbose"><code>--verbose</code></a>, <code>-v</code></dt><dd><p>Use verbose output (or <code>-vv</code> and <code>-vvv</code> for more verbose output)</p>
</dd><dt id="by-check--warn"><a href="#by-check--warn"><code>--warn</code></a> <i>rule</i></dt><dd><p>Treat the given rule as having severity 'warn'. Can be specified multiple times. Use 'all' to apply to all rules.</p>
</dd><dt id="by-check--watch"><a href="#by-check--watch"><code>--watch</code></a>, <code>-W</code></dt><dd><p>Watch files for changes and recheck files related to the changed files</p>
</dd></dl>

## by lint

Lint files, and fix what can be fixed with `--fix`

<h3 class="cli-reference">Usage</h3>

```
by lint [OPTIONS] [FILES]...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-lint--files"><a href="#by-lint--files"><code>FILES</code></a></dt><dd><p>List of files or directories to check, or <code>-</code> to read from stdin [default: .]</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-lint--add-ignore"><a href="#by-lint--add-ignore"><code>--add-ignore</code></a> <i>reason</i></dt><dd><p>Enable automatic additions of <code>ruff: ignore</code> comments to failing lines. Optionally provide a reason to append after the codes. In preview, add suppression comments with rule names instead</p>
</dd><dt id="by-lint--add-noqa"><a href="#by-lint--add-noqa"><code>--add-noqa</code></a> <i>reason</i></dt><dd><p>Enable automatic additions of <code>noqa</code> directives to failing lines. Optionally provide a reason to append after the codes</p>
</dd><dt id="by-lint--cache-dir"><a href="#by-lint--cache-dir"><code>--cache-dir</code></a> <i>cache-dir</i></dt><dd><p>Path to the cache directory</p>
<p>May also be set with the <code>RUFF_CACHE_DIR</code> environment variable.</p></dd><dt id="by-lint--color"><a href="#by-lint--color"><code>--color</code></a> <i>when</i></dt><dd><p>Control when colored output is used</p>
<p>Possible values:</p>
<ul>
<li><code>auto</code>:  Use color when writing to a terminal, unless overridden by the environment</li>
<li><code>always</code>:  Always display colors</li>
<li><code>never</code>:  Never display colors</li>
</ul></dd><dt id="by-lint--config"><a href="#by-lint--config"><code>--config</code></a> <i>config-option</i></dt><dd><p>Either a path to a TOML configuration file (<code>pyproject.toml</code> or <code>ruff.toml</code>, and <code>basedpython.toml</code> for <code>by lint</code> and <code>by format</code>), or a TOML <code>&lt;KEY&gt; = &lt;VALUE&gt;</code> pair (such as you might find in a <code>ruff.toml</code> configuration file) overriding a specific configuration option (e.g., <code>--config &quot;line-length = 100&quot;</code> or <code>--config &quot;format.quote-style = 'single'&quot;</code>). Overrides of individual settings using this option always take precedence over all configuration files, including configuration files that were also specified using <code>--config</code></p>
</dd><dt id="by-lint--diff"><a href="#by-lint--diff"><code>--diff</code></a></dt><dd><p>Avoid writing any fixed files back; instead, output a diff for each changed file to stdout, and exit 0 if there are no diffs. Implies <code>--fix-only</code></p>
</dd><dt id="by-lint--exclude"><a href="#by-lint--exclude"><code>--exclude</code></a> <i>file-pattern</i></dt><dd><p>List of paths, used to omit files and/or directories from analysis</p>
</dd><dt id="by-lint--exit-non-zero-on-fix"><a href="#by-lint--exit-non-zero-on-fix"><code>--exit-non-zero-on-fix</code></a></dt><dd><p>Exit with a non-zero status code if any files were modified via fix, even if no lint violations remain</p>
</dd><dt id="by-lint--exit-zero"><a href="#by-lint--exit-zero"><code>--exit-zero</code></a>, <code>-e</code></dt><dd><p>Exit with status code &quot;0&quot;, even upon detecting lint violations</p>
</dd><dt id="by-lint--extend-exclude"><a href="#by-lint--extend-exclude"><code>--extend-exclude</code></a> <i>file-pattern</i></dt><dd><p>Like --exclude, but adds additional files and directories on top of those already excluded</p>
</dd><dt id="by-lint--extend-fixable"><a href="#by-lint--extend-fixable"><code>--extend-fixable</code></a> <i>rule-code</i></dt><dd><p>Like --fixable, but adds additional rule codes on top of those already specified</p>
</dd><dt id="by-lint--extend-per-file-ignores"><a href="#by-lint--extend-per-file-ignores"><code>--extend-per-file-ignores</code></a> <i>extend-per-file-ignores</i></dt><dd><p>Like <code>--per-file-ignores</code>, but adds additional ignores on top of those already specified</p>
</dd><dt id="by-lint--extend-select"><a href="#by-lint--extend-select"><code>--extend-select</code></a> <i>rule-code</i></dt><dd><p>Like --select, but adds additional rule codes on top of those already specified</p>
</dd><dt id="by-lint--extension"><a href="#by-lint--extension"><code>--extension</code></a> <i>extension</i></dt><dd><p>List of mappings from file extension to language (one of <code>python</code>, <code>ipynb</code>, <code>pyi</code>). For example, to treat <code>.ipy</code> files as IPython notebooks, use <code>--extension ipy:ipynb</code></p>
</dd><dt id="by-lint--fix"><a href="#by-lint--fix"><code>--fix</code></a></dt><dd><p>Apply fixes to resolve lint violations. Use <code>--no-fix</code> to disable or <code>--unsafe-fixes</code> to include unsafe fixes</p>
</dd><dt id="by-lint--fix-only"><a href="#by-lint--fix-only"><code>--fix-only</code></a></dt><dd><p>Apply fixes to resolve lint violations, but don't report on, or exit non-zero for, leftover violations. Implies <code>--fix</code>. Use <code>--no-fix-only</code> to disable or <code>--unsafe-fixes</code> to include unsafe fixes</p>
</dd><dt id="by-lint--fixable"><a href="#by-lint--fixable"><code>--fixable</code></a> <i>rule-code</i></dt><dd><p>List of rule codes to treat as eligible for fix. Only applicable when fix itself is enabled (e.g., via <code>--fix</code>)</p>
</dd><dt id="by-lint--force-exclude"><a href="#by-lint--force-exclude"><code>--force-exclude</code></a></dt><dd><p>Enforce exclusions, even for paths passed to Ruff directly on the command-line. Use <code>--no-force-exclude</code> to disable</p>
</dd><dt id="by-lint--help"><a href="#by-lint--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-lint--ignore"><a href="#by-lint--ignore"><code>--ignore</code></a> <i>rule-code</i></dt><dd><p>Comma-separated list of rule codes to disable</p>
</dd><dt id="by-lint--ignore-noqa"><a href="#by-lint--ignore-noqa"><code>--ignore-noqa</code></a></dt><dd><p>Ignore any <code># noqa</code> comments</p>
</dd><dt id="by-lint--isolated"><a href="#by-lint--isolated"><code>--isolated</code></a></dt><dd><p>Ignore all configuration files</p>
</dd><dt id="by-lint--no-cache"><a href="#by-lint--no-cache"><code>--no-cache</code></a>, <code>-n</code></dt><dd><p>Disable cache reads</p>
<p>May also be set with the <code>RUFF_NO_CACHE</code> environment variable.</p></dd><dt id="by-lint--output-file"><a href="#by-lint--output-file"><code>--output-file</code></a>, <code>-o</code> <i>output-file</i></dt><dd><p>Specify file to write the linter output to (default: stdout)</p>
<p>May also be set with the <code>RUFF_OUTPUT_FILE</code> environment variable.</p></dd><dt id="by-lint--output-format"><a href="#by-lint--output-format"><code>--output-format</code></a> <i>output-format</i></dt><dd><p>Output serialization format for violations. The default serialization format is &quot;full&quot;</p>
<p>May also be set with the <code>RUFF_OUTPUT_FORMAT</code> environment variable.</p><p>Possible values:</p>
<ul>
<li><code>concise</code></li>
<li><code>full</code></li>
<li><code>json</code></li>
<li><code>json-lines</code></li>
<li><code>junit</code></li>
<li><code>grouped</code></li>
<li><code>github</code></li>
<li><code>gitlab</code></li>
<li><code>pylint</code></li>
<li><code>rdjson</code></li>
<li><code>azure</code></li>
<li><code>sarif</code></li>
</ul></dd><dt id="by-lint--per-file-ignores"><a href="#by-lint--per-file-ignores"><code>--per-file-ignores</code></a> <i>per-file-ignores</i></dt><dd><p>List of mappings from file pattern to code to exclude</p>
</dd><dt id="by-lint--preview"><a href="#by-lint--preview"><code>--preview</code></a></dt><dd><p>Enable preview mode; checks will include unstable rules and fixes. Use <code>--no-preview</code> to disable</p>
</dd><dt id="by-lint--quiet"><a href="#by-lint--quiet"><code>--quiet</code></a>, <code>-q</code></dt><dd><p>Print diagnostics, but nothing else</p>
</dd><dt id="by-lint--respect-gitignore"><a href="#by-lint--respect-gitignore"><code>--respect-gitignore</code></a></dt><dd><p>Respect file exclusions via <code>.gitignore</code> and other standard ignore files. Use <code>--no-respect-gitignore</code> to disable</p>
</dd><dt id="by-lint--select"><a href="#by-lint--select"><code>--select</code></a> <i>rule-code</i></dt><dd><p>Comma-separated list of rule codes to enable (or ALL, to enable all rules)</p>
</dd><dt id="by-lint--show-files"><a href="#by-lint--show-files"><code>--show-files</code></a></dt><dd><p>See the files Ruff will be run against with the current settings</p>
</dd><dt id="by-lint--show-fixes"><a href="#by-lint--show-fixes"><code>--show-fixes</code></a></dt><dd><p>Show an enumeration of all fixed lint violations. Use <code>--no-show-fixes</code> to disable</p>
</dd><dt id="by-lint--show-settings"><a href="#by-lint--show-settings"><code>--show-settings</code></a></dt><dd><p>See the settings Ruff will use to lint a given Python file</p>
</dd><dt id="by-lint--silent"><a href="#by-lint--silent"><code>--silent</code></a>, <code>-s</code></dt><dd><p>Disable all logging (but still exit with status code &quot;1&quot; upon detecting diagnostics)</p>
</dd><dt id="by-lint--statistics"><a href="#by-lint--statistics"><code>--statistics</code></a></dt><dd><p>Show counts for every rule with at least one violation</p>
</dd><dt id="by-lint--stdin-filename"><a href="#by-lint--stdin-filename"><code>--stdin-filename</code></a> <i>stdin-filename</i></dt><dd><p>The name of the file when passing it through stdin</p>
</dd><dt id="by-lint--target-version"><a href="#by-lint--target-version"><code>--target-version</code></a> <i>target-version</i></dt><dd><p>The minimum Python version that should be supported</p>
<p>Possible values:</p>
<ul>
<li><code>py37</code></li>
<li><code>py38</code></li>
<li><code>py39</code></li>
<li><code>py310</code></li>
<li><code>py311</code></li>
<li><code>py312</code></li>
<li><code>py313</code></li>
<li><code>py314</code></li>
<li><code>py315</code></li>
</ul></dd><dt id="by-lint--unfixable"><a href="#by-lint--unfixable"><code>--unfixable</code></a> <i>rule-code</i></dt><dd><p>List of rule codes to treat as ineligible for fix. Only applicable when fix itself is enabled (e.g., via <code>--fix</code>)</p>
</dd><dt id="by-lint--unsafe-fixes"><a href="#by-lint--unsafe-fixes"><code>--unsafe-fixes</code></a></dt><dd><p>Include fixes that may not retain the original intent of the code. Use <code>--no-unsafe-fixes</code> to disable</p>
</dd><dt id="by-lint--verbose"><a href="#by-lint--verbose"><code>--verbose</code></a>, <code>-v</code></dt><dd><p>Enable verbose logging</p>
</dd><dt id="by-lint--watch"><a href="#by-lint--watch"><code>--watch</code></a>, <code>-w</code></dt><dd><p>Run in watch mode by re-running whenever files change</p>
</dd></dl>

## by format

Format files

<h3 class="cli-reference">Usage</h3>

```
by format [OPTIONS] [FILES]...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-format--files"><a href="#by-format--files"><code>FILES</code></a></dt><dd><p>List of files or directories to format, or <code>-</code> to read from stdin [default: .]</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-format--cache-dir"><a href="#by-format--cache-dir"><code>--cache-dir</code></a> <i>cache-dir</i></dt><dd><p>Path to the cache directory</p>
<p>May also be set with the <code>RUFF_CACHE_DIR</code> environment variable.</p></dd><dt id="by-format--check"><a href="#by-format--check"><code>--check</code></a></dt><dd><p>Avoid writing any formatted files back; instead, exit with a non-zero status code if any files would have been modified, and zero otherwise</p>
</dd><dt id="by-format--color"><a href="#by-format--color"><code>--color</code></a> <i>when</i></dt><dd><p>Control when colored output is used</p>
<p>Possible values:</p>
<ul>
<li><code>auto</code>:  Use color when writing to a terminal, unless overridden by the environment</li>
<li><code>always</code>:  Always display colors</li>
<li><code>never</code>:  Never display colors</li>
</ul></dd><dt id="by-format--config"><a href="#by-format--config"><code>--config</code></a> <i>config-option</i></dt><dd><p>Either a path to a TOML configuration file (<code>pyproject.toml</code> or <code>ruff.toml</code>, and <code>basedpython.toml</code> for <code>by lint</code> and <code>by format</code>), or a TOML <code>&lt;KEY&gt; = &lt;VALUE&gt;</code> pair (such as you might find in a <code>ruff.toml</code> configuration file) overriding a specific configuration option (e.g., <code>--config &quot;line-length = 100&quot;</code> or <code>--config &quot;format.quote-style = 'single'&quot;</code>). Overrides of individual settings using this option always take precedence over all configuration files, including configuration files that were also specified using <code>--config</code></p>
</dd><dt id="by-format--diff"><a href="#by-format--diff"><code>--diff</code></a></dt><dd><p>Avoid writing any formatted files back; instead, exit with a non-zero status code and the difference between the current file and how the formatted file would look like</p>
</dd><dt id="by-format--exclude"><a href="#by-format--exclude"><code>--exclude</code></a> <i>file-pattern</i></dt><dd><p>List of paths, used to omit files and/or directories from analysis</p>
</dd><dt id="by-format--exit-non-zero-on-format"><a href="#by-format--exit-non-zero-on-format"><code>--exit-non-zero-on-format</code></a>, <code>--exit-non-zero-on-fix</code></dt><dd><p>Exit with a non-zero status code if any files were modified via format, even if all files were formatted successfully</p>
</dd><dt id="by-format--extend-exclude"><a href="#by-format--extend-exclude"><code>--extend-exclude</code></a> <i>file-pattern</i></dt><dd><p>Like --exclude, but adds additional files and directories on top of those already excluded</p>
</dd><dt id="by-format--extension"><a href="#by-format--extension"><code>--extension</code></a> <i>extension</i></dt><dd><p>List of mappings from file extension to language (one of <code>python</code>, <code>ipynb</code>, <code>pyi</code>). For example, to treat <code>.ipy</code> files as IPython notebooks, use <code>--extension ipy:ipynb</code></p>
</dd><dt id="by-format--force-exclude"><a href="#by-format--force-exclude"><code>--force-exclude</code></a></dt><dd><p>Enforce exclusions, even for paths passed to Ruff directly on the command-line. Use <code>--no-force-exclude</code> to disable</p>
</dd><dt id="by-format--help"><a href="#by-format--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-format--isolated"><a href="#by-format--isolated"><code>--isolated</code></a></dt><dd><p>Ignore all configuration files</p>
</dd><dt id="by-format--line-length"><a href="#by-format--line-length"><code>--line-length</code></a> <i>line-length</i></dt><dd><p>Set the line-length</p>
</dd><dt id="by-format--no-cache"><a href="#by-format--no-cache"><code>--no-cache</code></a>, <code>-n</code></dt><dd><p>Disable cache reads</p>
<p>May also be set with the <code>RUFF_NO_CACHE</code> environment variable.</p></dd><dt id="by-format--output-format"><a href="#by-format--output-format"><code>--output-format</code></a> <i>output-format</i></dt><dd><p>Output serialization format for violations, when used with <code>--check</code>. The default serialization format is &quot;full&quot;</p>
<p>May also be set with the <code>RUFF_OUTPUT_FORMAT</code> environment variable.</p><p>Possible values:</p>
<ul>
<li><code>concise</code></li>
<li><code>full</code></li>
<li><code>json</code></li>
<li><code>json-lines</code></li>
<li><code>junit</code></li>
<li><code>grouped</code></li>
<li><code>github</code></li>
<li><code>gitlab</code></li>
<li><code>pylint</code></li>
<li><code>rdjson</code></li>
<li><code>azure</code></li>
<li><code>sarif</code></li>
</ul></dd><dt id="by-format--preview"><a href="#by-format--preview"><code>--preview</code></a></dt><dd><p>Enable preview mode; enables unstable formatting. Use <code>--no-preview</code> to disable</p>
</dd><dt id="by-format--quiet"><a href="#by-format--quiet"><code>--quiet</code></a>, <code>-q</code></dt><dd><p>Print diagnostics, but nothing else</p>
</dd><dt id="by-format--range"><a href="#by-format--range"><code>--range</code></a> <i>range</i></dt><dd><p>When specified, Ruff will try to only format the code in the given range.
It might be necessary to extend the start backwards or the end forwards, to fully enclose a logical line.
The <code>&lt;RANGE&gt;</code> uses the format <code>&lt;start_line&gt;:&lt;start_column&gt;-&lt;end_line&gt;:&lt;end_column&gt;</code>.</p>
<ul>
<li>The line and column numbers are 1 based.</li>
<li>The column specifies the nth-unicode codepoint on that line.</li>
<li>The end offset is exclusive.</li>
<li>The column numbers are optional. You can write <code>--range=1-2</code> instead of <code>--range=1:1-2:1</code>.</li>
<li>The end position is optional. You can write <code>--range=2</code> to format the entire document starting from the second line.</li>
<li>The start position is optional. You can write <code>--range=-3</code> to format the first three lines of the document.</li>
</ul>
<p>The option can only be used when formatting a single file. Range formatting of notebooks is unsupported.</p>
</dd><dt id="by-format--respect-gitignore"><a href="#by-format--respect-gitignore"><code>--respect-gitignore</code></a></dt><dd><p>Respect file exclusions via <code>.gitignore</code> and other standard ignore files. Use <code>--no-respect-gitignore</code> to disable</p>
</dd><dt id="by-format--silent"><a href="#by-format--silent"><code>--silent</code></a>, <code>-s</code></dt><dd><p>Disable all logging (but still exit with status code &quot;1&quot; upon detecting diagnostics)</p>
</dd><dt id="by-format--stdin-filename"><a href="#by-format--stdin-filename"><code>--stdin-filename</code></a> <i>stdin-filename</i></dt><dd><p>The name of the file when passing it through stdin</p>
</dd><dt id="by-format--target-version"><a href="#by-format--target-version"><code>--target-version</code></a> <i>target-version</i></dt><dd><p>The minimum Python version that should be supported</p>
<p>Possible values:</p>
<ul>
<li><code>py37</code></li>
<li><code>py38</code></li>
<li><code>py39</code></li>
<li><code>py310</code></li>
<li><code>py311</code></li>
<li><code>py312</code></li>
<li><code>py313</code></li>
<li><code>py314</code></li>
<li><code>py315</code></li>
</ul></dd><dt id="by-format--verbose"><a href="#by-format--verbose"><code>--verbose</code></a>, <code>-v</code></dt><dd><p>Enable verbose logging</p>
</dd></dl>

## by server

Start the language server

<h3 class="cli-reference">Usage</h3>

```
by server
```

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-server--help"><a href="#by-server--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help</p>
</dd></dl>

## by ruff

Run ruff's own command line, as `by ruff check` or `by ruff format`

<h3 class="cli-reference">Usage</h3>

```
by ruff [ARGS]...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-ruff--args"><a href="#by-ruff--args"><code>ARGS</code></a></dt></dl>



## by ty

Run ty's own command line, as `by ty check`, with ty's own defaults

<h3 class="cli-reference">Usage</h3>

```
by ty [ARGS]...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-ty--args"><a href="#by-ty--args"><code>ARGS</code></a></dt></dl>



## by version

Display by's version

<h3 class="cli-reference">Usage</h3>

```
by version [OPTIONS]
```

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-version--help"><a href="#by-version--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help</p>
</dd><dt id="by-version--output-format"><a href="#by-version--output-format"><code>--output-format</code></a> <i>output-format</i></dt><dd><p>The format in which to display the version information</p>
<p>[default: text]</p><p>Possible values:</p>
<ul>
<li><code>text</code></li>
<li><code>json</code></li>
</ul></dd></dl>

## by generate-shell-completion

Generate shell completion

<h3 class="cli-reference">Usage</h3>

```
by generate-shell-completion <SHELL>
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-generate-shell-completion--shell"><a href="#by-generate-shell-completion--shell"><code>SHELL</code></a></dt></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-generate-shell-completion--help"><a href="#by-generate-shell-completion--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help</p>
</dd></dl>

## by explain

Explain the rules of `by check` and `by lint`

<h3 class="cli-reference">Usage</h3>

```
by explain <COMMAND>
```

<h3 class="cli-reference">Commands</h3>

<dl class="cli-reference"><dt><a href="#by-explain-rule"><code>by explain rule</code></a></dt><dd><p>Explain a rule (or all rules)</p></dd>
<dt><a href="#by-explain-help"><code>by explain help</code></a></dt><dd><p>Print this message or the help of the given subcommand(s)</p></dd>
</dl>

### by explain rule

Explain a rule (or all rules)

<h3 class="cli-reference">Usage</h3>

```
by explain rule [OPTIONS] [RULE]
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-explain-rule--rule"><a href="#by-explain-rule--rule"><code>RULE</code></a></dt><dd><p>Rule to explain</p>
<p>Defaults to all rules if omitted.</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-explain-rule--help"><a href="#by-explain-rule--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-explain-rule--output-format"><a href="#by-explain-rule--output-format"><code>--output-format</code></a> <i>output-format</i></dt><dd><p>Output format</p>
<p>[default: text]</p><p>Possible values:</p>
<ul>
<li><code>text</code></li>
<li><code>json</code></li>
</ul></dd></dl>

### by explain help

Print this message or the help of the given subcommand(s)

<h3 class="cli-reference">Usage</h3>

```
by explain help [COMMAND]
```

## by run

Transpile and run a module with `python -m <module>`

<h3 class="cli-reference">Usage</h3>

```
by run [OPTIONS] [MODULE] [ARGS]...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-run--module"><a href="#by-run--module"><code>MODULE</code></a></dt><dd><p>module to run (e.g. <code>by run main</code> looks for main.by), or the path of a <code>.by</code> or <code>.py</code> file of the project, which runs as <code>python path/to/file.py</code> runs one: as <code>__main__</code> in no package, with its own directory at the head of <code>sys.path</code> [default: the <code>run.main</code> entry point configured for the project]</p>
</dd><dt id="by-run--args"><a href="#by-run--args"><code>ARGS</code></a></dt><dd><p>arguments forwarded to the program, as <code>sys.argv[1:]</code></p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-run--compiled"><a href="#by-run--compiled"><code>--compiled</code></a></dt><dd><p>Compile every imported module to a native extension first.</p>
<p>A function the compiler declines still runs — from the interpreted source embedded in the extension — so this changes speed, not behaviour. Needs a C toolchain and python development headers.</p>
<p>The entry module itself stays interpreted: running something as <code>__main__</code> needs a code object, and an extension module has none.</p>
</dd><dt id="by-run--coverage"><a href="#by-run--coverage"><code>--coverage</code></a> <i>path</i></dt><dd><p>Measure which lines run, with coverage.py, and write them to PATH as an LCOV report.</p>
<p>A transpiled module is reported against its <code>.by</code> file and lines: a <code>.by</code> line is covered when any statement written for it ran. The project's coverage.py configuration applies, and coverage.py has to be installed in the interpreter the program runs on.</p>
</dd><dt id="by-run--help"><a href="#by-run--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-run--in-place"><a href="#by-run--in-place"><code>--in-place</code></a></dt><dd><p>Run against the project's own directories, which <code>by run</code> always does.</p>
<p>The default, taken for the clients that pass it. The working directory, <code>__file__</code> and a package's <code>__path__</code> are the project's, so what the program writes lands where python would put it. Each <code>.by</code> module is imported from its transpile, kept in the user cache directory rather than in the project, by the program and by every python it starts, and a <code>.by</code> saved while it runs is transpiled again when it is next imported.</p>
</dd><dt id="by-run--launcher"><a href="#by-run--launcher"><code>--launcher</code></a> <i>path</i></dt><dd><p>A program to start the interpreter through, such as a debugger that has to be the process the program runs in.</p>
<p>The interpreter is chosen exactly as it is without this, and the program is started as <code>LAUNCHER &lt;interpreter&gt; &lt;runner&gt; &lt;module&gt; &lt;args&gt;</code>: the launcher is handed the interpreter <code>by run</code> chose rather than having to name one, and is run once, for the program — never for the version probe, which is made against the interpreter itself.</p>
</dd><dt id="by-run--min-version"><a href="#by-run--min-version"><code>--min-version</code></a> <i>version</i></dt><dd><p>minimum Python version the output must run on [default: the version of the interpreter that will run it]</p>
</dd><dt id="by-run--no-unique-loop-bindings"><a href="#by-run--no-unique-loop-bindings"><code>--no-unique-loop-bindings</code></a></dt><dd><p>leave a closure made inside a loop sharing the loop's one binding, as python does, instead of binding the values of the iteration it was made in</p>
</dd><dt id="by-run--notes"><a href="#by-run--notes"><code>--notes</code></a> <i>path</i></dt><dd><p>write what <code>by run</code> says once the program has ended — a coverage report or profile it did not write — to PATH instead of stderr, one JSON object a line</p>
<p>for an editor that shows the last line a command wrote as what came of it: on stderr, <code>by run</code>'s own lines would come after the program's. each line is <code>{&quot;level&quot;:&quot;warning&quot;,&quot;message&quot;:&quot;no profile was written: …&quot;}</code>, its level <code>note</code>, <code>warning</code> or <code>error</code>. a file that cannot be written makes a program that exited 0 exit 1</p>
</dd><dt id="by-run--profile"><a href="#by-run--profile"><code>--profile</code></a> <i>path</i></dt><dd><p>profile the program with cProfile and write the snapshot to PATH, as the <code>pstats</code> file <code>cProfile</code> writes (<code>.pstat</code>)</p>
<p>every function of a transpiled module is named by its <code>.by</code> file and the <code>.by</code> line it starts at, so a profile viewer's way to a function's source leads to the file it was written in. the runtime's helpers are named <code>&lt;by runtime&gt;</code>, at the line of <code>_by_runtime.py</code> they start on. the profile starts at the program's first line and ends after its last <code>atexit</code> handler, and by's own code is not in it: the loader it puts on each module is folded into python's import machinery, which called it</p>
</dd><dt id="by-run--python"><a href="#by-run--python"><code>--python</code></a>, <code>--venv</code> <i>path</i></dt><dd><p>The interpreter to run on, or the environment holding it. A bare name that is neither, like <code>python3.14</code>, is found on <code>PATH</code>.</p>
<p>Defaults to the project environment — the same one <code>by check</code> resolves imports against — then <code>$PYTHON</code>, then <code>python3</code> on <code>PATH</code>.</p>
</dd><dt id="by-run--source-root"><a href="#by-run--source-root"><code>--source-root</code></a> <i>dir</i></dt><dd><p>a directory to resolve the project's modules from as one of its own, after the module roots its configuration or its layout gives: a source root, as an editor marks one. repeatable</p>
<p>a relative path is taken from the working directory, a directory that is already a module root keeps its place, and a path that is no directory is skipped with a warning. a root inside the project is laid out with it, so a program <code>by run</code> runs has it on its <code>PYTHONPATH</code> after the project's module roots. one outside it is not, and an import from it is reported as <code>shadowed-first-party-module</code>, or in <code>by repl</code>, which leaves it out, as unresolved. a wheel and the project's <code>api.lock</code> hold only what its own module roots do</p>
</dd><dt id="by-run--runtime-raises-checks"><a href="#by-run--runtime-raises-checks"><code>--runtime-raises-checks</code></a></dt><dd><p>wrap every function with a <code>raises</code> clause in a runtime guard that fails when it raises something the clause does not include</p>
</dd><dt id="by-run--soundness"><a href="#by-run--soundness"><code>--soundness</code></a> <i>spec</i></dt><dd><p>which runtime type-soundness checks to insert: <code>default</code>, <code>all</code> (adds the opt-in <code>parameters</code> entry checks), <code>none</code>, or a comma-separated subset of <code>generic-calls</code>, <code>projections</code>, <code>iterations</code>, <code>assignments</code>, <code>returns</code>, <code>arguments</code>, <code>parameters</code> [default: the project's <code>build.soundness</code> for <code>build</code> and <code>compile</code>, else <code>default</code>]</p>
</dd><dt id="by-run--stamp"><a href="#by-run--stamp"><code>--stamp</code></a> <i>name=value</i></dt><dd><p>supply a <code>build:</code> stamp, as <code>NAME=VALUE</code>. repeatable. overrides whatever this build could have worked out for itself, which is what a CI job that knows its own commit wants</p>
</dd></dl>

## by repl

start an interactive session in basedpython

each input is checked and transpiled as the continuation of the module made of the inputs that ran before it, and runs in one python process that lives as long as the session. the session runs against the project's own directories as `by run` runs a program, so its modules import as they do in a program

<h3 class="cli-reference">Usage</h3>

```
by repl [OPTIONS]
```

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-repl--events"><a href="#by-repl--events"><code>--events</code></a> <i>[host:]port</i></dt><dd><p>tell an editor what the session reads standard input for, on a connection of its own</p>
<p><code>by repl</code> connects to PORT, on the loopback interface unless HOST names another machine, and writes a line of JSON there each time it waits for an input, the program reads standard input, an input joins the session, or an input finishes: a console that talks to it through pipes cannot tell otherwise whether a line it sends is an input or a line for the program. the first line carries the token <code>BY_REPL_EVENTS_TOKEN</code> holds, for the editor to know the connection is the session's. a line <code>{&quot;interrupt&quot;: true}</code> the editor writes there interrupts the session as ctrl-c does, but on windows. the editor closing the connection is the end of the session's standard input</p>
</dd><dt id="by-repl--help"><a href="#by-repl--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-repl--in-place"><a href="#by-repl--in-place"><code>--in-place</code></a></dt><dd><p>run against the project's own directories, which <code>by repl</code> always does, as <code>by run</code> does</p>
<p>the default, taken for the clients that pass it. the working directory, <code>__file__</code> and a package's <code>__path__</code> are the project's, so what the session writes lands where python would put it. each <code>.by</code> module is imported from its transpile, kept in the user cache directory, by the session and by every python it starts</p>
</dd><dt id="by-repl--min-version"><a href="#by-repl--min-version"><code>--min-version</code></a> <i>version</i></dt><dd><p>minimum Python version the session's python must run on [default: the version of the interpreter that will run it]</p>
</dd><dt id="by-repl--module"><a href="#by-repl--module"><code>--module</code></a> <i>module</i></dt><dd><p>start in MODULE, a module of the project named, or the path of a file of it, as <code>by run</code> takes one: it runs first, as <code>__main__</code>, and the session goes on from it with its names, as <code>python -i -m MODULE</code> and <code>python -i path/to/file.py</code> do</p>
<p>the module's source is the session's first, and each input is checked and transpiled as its continuation, as the module itself, so a relative import resolves in an input as it does in the module. a file given by its path runs as a script, in no package, so a relative import fails in it at runtime as in python. its <code>def main</code> is a function like any other in a session: nothing calls it</p>
</dd><dt id="by-repl--no-unique-loop-bindings"><a href="#by-repl--no-unique-loop-bindings"><code>--no-unique-loop-bindings</code></a></dt><dd><p>leave a closure made inside a loop sharing the loop's one binding, as python does, instead of binding the values of the iteration it was made in</p>
</dd><dt id="by-repl--python"><a href="#by-repl--python"><code>--python</code></a>, <code>--venv</code> <i>path</i></dt><dd><p>the interpreter to run on, or the environment holding it, as <code>by run</code> takes it</p>
</dd><dt id="by-repl--source-root"><a href="#by-repl--source-root"><code>--source-root</code></a> <i>dir</i></dt><dd><p>a directory to resolve the project's modules from as one of its own, after the module roots its configuration or its layout gives: a source root, as an editor marks one. repeatable</p>
<p>a relative path is taken from the working directory, a directory that is already a module root keeps its place, and a path that is no directory is skipped with a warning. a root inside the project is laid out with it, so a program <code>by run</code> runs has it on its <code>PYTHONPATH</code> after the project's module roots. one outside it is not, and an import from it is reported as <code>shadowed-first-party-module</code>, or in <code>by repl</code>, which leaves it out, as unresolved. a wheel and the project's <code>api.lock</code> hold only what its own module roots do</p>
</dd><dt id="by-repl--runtime-raises-checks"><a href="#by-repl--runtime-raises-checks"><code>--runtime-raises-checks</code></a></dt><dd><p>wrap every function with a <code>raises</code> clause in a runtime guard that fails when it raises something the clause does not include</p>
</dd><dt id="by-repl--session-file"><a href="#by-repl--session-file"><code>--session-file</code></a> <i>path</i></dt><dd><p>keep PATH holding the session's source: the inputs that ran, in order</p>
<p>for an editor's console, whose completion is asked of the module this file holds followed by the input being typed</p>
</dd><dt id="by-repl--soundness"><a href="#by-repl--soundness"><code>--soundness</code></a> <i>spec</i></dt><dd><p>which runtime type-soundness checks to insert: <code>default</code>, <code>all</code> (adds the opt-in <code>parameters</code> entry checks), <code>none</code>, or a comma-separated subset of <code>generic-calls</code>, <code>projections</code>, <code>iterations</code>, <code>assignments</code>, <code>returns</code>, <code>arguments</code>, <code>parameters</code> [default: the project's <code>build.soundness</code> for <code>build</code> and <code>compile</code>, else <code>default</code>]</p>
</dd><dt id="by-repl--stamp"><a href="#by-repl--stamp"><code>--stamp</code></a> <i>name=value</i></dt><dd><p>supply a <code>build:</code> stamp, as <code>NAME=VALUE</code>. repeatable. overrides whatever this build could have worked out for itself, which is what a CI job that knows its own commit wants</p>
</dd></dl>

## by init

Start a new project.

Writes a `pyproject.toml` that names the basedpython build backend, a `src` layout, and a python version the checker, the transpiler and the interpreter all agree on — so the project is installable, runnable and publishable from the moment it exists.

<h3 class="cli-reference">Usage</h3>

```
by init [OPTIONS] [PATH]
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-init--path"><a href="#by-init--path"><code>PATH</code></a></dt><dd><p>Where to create the project [default: the current directory]</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-init--app"><a href="#by-init--app"><code>--app</code></a></dt><dd><p>Create an application, with an entry point <code>by run</code> uses. The default</p>
</dd><dt id="by-init--git-merge"><a href="#by-init--git-merge"><code>--git-merge</code></a></dt><dd><p>Set up git's merges of the project, a new one or one already there: <code>by merge-driver</code> as the merge driver for its python and basedpython files and its <code>api.lock</code>, in its <code>.gitattributes</code> and the repository's git configuration. Asked on a terminal without this or <code>--no-git-merge</code></p>
</dd><dt id="by-init--help"><a href="#by-init--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-init--lib"><a href="#by-init--lib"><code>--lib</code></a></dt><dd><p>Create a library: no entry point, the same packaging</p>
</dd><dt id="by-init--name"><a href="#by-init--name"><code>--name</code></a> <i>name</i></dt><dd><p>The project's name [default: the directory's name]</p>
</dd><dt id="by-init--no-git-merge"><a href="#by-init--no-git-merge"><code>--no-git-merge</code></a></dt><dd><p>Leave git's merges of the project as they are</p>
</dd><dt id="by-init--no-sync"><a href="#by-init--no-sync"><code>--no-sync</code></a></dt><dd><p>Don't create the new project's environment. Without this, <code>by init</code> runs <code>uv sync</code> in the new project, which creates its <code>.venv</code> on the python the project targets</p>
</dd><dt id="by-init--python-version"><a href="#by-init--python-version"><code>--python-version</code></a> <i>version</i></dt><dd><p>The python version to target [default: the version of the project environment's interpreter]</p>
</dd></dl>

## by build

Build the project as python.

The output is the whole project, not only the transpiled half: every `.by` file becomes a `.py`, and every other file — a hand-written `.py`, a `py.typed`, a template, a data file — is carried over to the same place. What the previous build wrote and this one did not is deleted.

<h3 class="cli-reference">Usage</h3>

```
by build [OPTIONS]
```

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-build--help"><a href="#by-build--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-build--min-version"><a href="#by-build--min-version"><code>--min-version</code></a> <i>version</i></dt><dd><p>minimum Python version the output must run on [default: the project's configured python version]</p>
</dd><dt id="by-build--no-unique-loop-bindings"><a href="#by-build--no-unique-loop-bindings"><code>--no-unique-loop-bindings</code></a></dt><dd><p>leave a closure made inside a loop sharing the loop's one binding, as python does, instead of binding the values of the iteration it was made in</p>
</dd><dt id="by-build--out"><a href="#by-build--out"><code>--out</code></a>, <code>-o</code> <i>dir</i></dt><dd><p>Where to write the output [default: <code>build</code> in the project root, or <code>dist</code> with <code>--wheels</code>]</p>
</dd><dt id="by-build--output-format"><a href="#by-build--output-format"><code>--output-format</code></a> <i>output-format</i></dt><dd><p>The format to print the build's diagnostics in, as <code>by check</code> takes it.</p>
<p>They go to stderr whatever the format, among the lines saying what the build wrote, so a structured format is what lets a CI job or an editor read them out of the rest.</p>
<p>May also be set with the <code>TY_OUTPUT_FORMAT</code> environment variable.</p><p>Possible values:</p>
<ul>
<li><code>full</code>:  Print diagnostics verbosely, with context and helpful hints (default)</li>
<li><code>concise</code>:  Print diagnostics concisely, one per line</li>
<li><code>gitlab</code>:  Print diagnostics in the JSON format expected by GitLab Code Quality reports</li>
<li><code>github</code>:  Print diagnostics in the format used by GitHub Actions workflow error annotations</li>
<li><code>junit</code>:  Print diagnostics as a JUnit-style XML report</li>
<li><code>sarif</code>:  Print diagnostics as a SARIF report</li>
</ul></dd><dt id="by-build--print-manifest"><a href="#by-build--print-manifest"><code>--print-manifest</code></a></dt><dd><p>Report what the build read and produced, as <code>&lt;kind&gt; &lt;value&gt;</code> lines.</p>
<p><code>input &lt;path&gt;</code> for every file the project is made of — what a source distribution has to carry to rebuild into the same thing — <code>laid-out {&quot;destination&quot;: &lt;path&gt;, &quot;source&quot;: &lt;path&gt;}</code> for every file of the tree laid out from one of them, <code>package &lt;name&gt;</code> for every top-level package that came out, <code>namespace-package &lt;name&gt;</code> for every namespace package the project declares at the top of a packaging root that came out, and <code>requires &lt;specifier&gt;</code> for every distribution the lowering makes the output import, such as <code>typing_extensions</code> for an older python.</p>
<p>The packaging backend reads these lines. It also passes <code>--layout wheel</code>, which is for it alone and lays the tree out as a wheel installs it.</p>
</dd><dt id="by-build--source-root"><a href="#by-build--source-root"><code>--source-root</code></a> <i>dir</i></dt><dd><p>a directory to resolve the project's modules from as one of its own, after the module roots its configuration or its layout gives: a source root, as an editor marks one. repeatable</p>
<p>a relative path is taken from the working directory, a directory that is already a module root keeps its place, and a path that is no directory is skipped with a warning. a root inside the project is laid out with it, so a program <code>by run</code> runs has it on its <code>PYTHONPATH</code> after the project's module roots. one outside it is not, and an import from it is reported as <code>shadowed-first-party-module</code>, or in <code>by repl</code>, which leaves it out, as unresolved. a wheel and the project's <code>api.lock</code> hold only what its own module roots do</p>
</dd><dt id="by-build--runtime-raises-checks"><a href="#by-build--runtime-raises-checks"><code>--runtime-raises-checks</code></a></dt><dd><p>wrap every function with a <code>raises</code> clause in a runtime guard that fails when it raises something the clause does not include</p>
</dd><dt id="by-build--soundness"><a href="#by-build--soundness"><code>--soundness</code></a> <i>spec</i></dt><dd><p>which runtime type-soundness checks to insert: <code>default</code>, <code>all</code> (adds the opt-in <code>parameters</code> entry checks), <code>none</code>, or a comma-separated subset of <code>generic-calls</code>, <code>projections</code>, <code>iterations</code>, <code>assignments</code>, <code>returns</code>, <code>arguments</code>, <code>parameters</code> [default: the project's <code>build.soundness</code> for <code>build</code> and <code>compile</code>, else <code>default</code>]</p>
</dd><dt id="by-build--stamp"><a href="#by-build--stamp"><code>--stamp</code></a> <i>name=value</i></dt><dd><p>supply a <code>build:</code> stamp, as <code>NAME=VALUE</code>. repeatable. overrides whatever this build could have worked out for itself, which is what a CI job that knows its own commit wants</p>
</dd><dt id="by-build--wheels"><a href="#by-build--wheels"><code>--wheels</code></a></dt><dd><p>Build one publishable wheel per python version, and a source distribution, into <code>dist/</code>.</p>
<p>Each wheel is lowered to the version it is tagged for, so an installer hands every interpreter the best wheel it can use rather than one lowered to the oldest python the project supports. Needs <code>uv</code>, which does the packaging. A wheel holds what the project's configuration lays out, so it takes no <code>--source-root</code>.</p>
</dd></dl>

## by restage

Recompute the slots of a set of edited files in a build tree that already exists.

What a debugger needs to give an edit to a program running out of the tree `by build` or `by compile` wrote, where nothing the user edits is the file the interpreter compiled: a `.by` because it was transpiled, a hand-written `.py` because it was copied. This produces what each file's slot in the tree should now hold, and the one `_by_sourcemap.py` that describes all of them together. A program `by run` runs is given one with `by retranspile` instead.

It **writes nothing** and prints JSON. The caller writes the bytes, because the caller is the only one that can take the write back when the replacement it was for is refused.

Editors should send `by/transpileForBuild` to the language server instead, which answers the same question out of a project database that is already warm. This is the same operation for everything that is not an editor — `bpd`, a script, a test.

<h3 class="cli-reference">Usage</h3>

```
by restage [OPTIONS] <BUILD_DIR> <FILE>...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-restage--build_directory"><a href="#by-restage--build_directory"><code>BUILD_DIRECTORY</code></a></dt><dd><p>The build tree the program is running out of</p>
</dd><dt id="by-restage--files"><a href="#by-restage--files"><code>FILES</code></a></dt><dd><p>The files in the project that were edited. Name every file of one edit together: they share a sourcemap, and re-staging them one at a time answers with a map per file that each drop the others' entries</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-restage--help"><a href="#by-restage--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-restage--source-root"><a href="#by-restage--source-root"><code>--source-root</code></a> <i>dir</i></dt><dd><p>a directory to resolve the project's modules from as one of its own, after the module roots its configuration or its layout gives: a source root, as an editor marks one. repeatable</p>
<p>a relative path is taken from the working directory, a directory that is already a module root keeps its place, and a path that is no directory is skipped with a warning. a root inside the project is laid out with it, so a program <code>by run</code> runs has it on its <code>PYTHONPATH</code> after the project's module roots. one outside it is not, and an import from it is reported as <code>shadowed-first-party-module</code>, or in <code>by repl</code>, which leaves it out, as unresolved. a wheel and the project's <code>api.lock</code> hold only what its own module roots do</p>
</dd></dl>

## by compile

Compile .by and .py files to native CPython extension modules.

A function the compiler cannot lower natively is left to its interpreted definition rather than failing the build, so compilation is always partial-credit. `--verbose` reports each one and why.

<h3 class="cli-reference">Usage</h3>

```
by compile [OPTIONS] [FILE]...
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-compile--files"><a href="#by-compile--files"><code>FILES</code></a></dt><dd><p>Files to compile. Defaults to every <code>.by</code> and <code>.py</code> file under the project root</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-compile--annotate"><a href="#by-compile--annotate"><code>--annotate</code></a></dt><dd><p>Write a <code>&lt;module&gt;.annotated</code> report next to the generated C: each function's BIR, whether it is infallible, and for every function left interpreted, the reason why</p>
</dd><dt id="by-compile--emit-c-only"><a href="#by-compile--emit-c-only"><code>--emit-c-only</code></a></dt><dd><p>Emit the generated C without invoking the C compiler</p>
</dd><dt id="by-compile--help"><a href="#by-compile--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-compile--licence-recheck"><a href="#by-compile--licence-recheck"><code>--licence-recheck</code></a></dt><dd><p>Have every call that skipped a lookup re-ask it at runtime, and abort naming the class and the member when the answer is not the body it was about to run.</p>
<p>The compiler licenses a call to go straight to a compiled body when nothing can have put something else under the name — a class python can neither subclass nor rebind a method on, a receiver whose type still matches. A licence that is wrong is a silent wrong answer: an override that stops being seen, a rebinding nothing notices. This turns every one of those into a crash instead.</p>
<p>It costs the lookup each licence exists to avoid, so it is for tests and for chasing a wrong answer, not for a build that has to be fast.</p>
</dd><dt id="by-compile--no-any"><a href="#by-compile--no-any"><code>--no-any</code></a></dt><dd><p>Fail the build when a compiled function has a gradual type.</p>
<p>A contract about predictability rather than a speed switch: a gradual type still compiles, through python's object protocol, so it costs speed with nothing to say so.</p>
</dd><dt id="by-compile--no-unique-loop-bindings"><a href="#by-compile--no-unique-loop-bindings"><code>--no-unique-loop-bindings</code></a></dt><dd><p>leave a closure made inside a loop sharing the loop's one binding, as python does, instead of binding the values of the iteration it was made in</p>
</dd><dt id="by-compile--no-verify-install"><a href="#by-compile--no-verify-install"><code>--no-verify-install</code></a></dt><dd><p>Leave out the import-time check that every class reported as compiled is the class standing under its own name.</p>
<p>The check runs once per module at import and raises <code>ImportError</code> naming the class when what was installed is not what was emitted for it. It is on by default: a class that quietly leaves its interpreted definition standing answers exactly as that definition does, so nothing else detects one.</p>
</dd><dt id="by-compile--out"><a href="#by-compile--out"><code>--out</code></a>, <code>--output</code>, <code>-o</code> <i>dir</i></dt><dd><p>Where to write the generated C and the extension modules [default: <code>build</code> in the project root].</p>
<p>The same directory <code>by build</code> writes, and the same flag names it — <code>--output</code> is kept because it was the only spelling this command took.</p>
</dd><dt id="by-compile--output-format"><a href="#by-compile--output-format"><code>--output-format</code></a> <i>output-format</i></dt><dd><p>The format to print the compile's diagnostics in, as <code>by check</code> takes it: what the check and the transpile report, and with <code>--verbose</code>, every function left to its interpreted definition.</p>
<p>They go to stderr whatever the format, among the lines saying what the compile wrote, so a structured format is what lets a CI job or an editor read them out of the rest.</p>
<p>May also be set with the <code>TY_OUTPUT_FORMAT</code> environment variable.</p><p>Possible values:</p>
<ul>
<li><code>full</code>:  Print diagnostics verbosely, with context and helpful hints (default)</li>
<li><code>concise</code>:  Print diagnostics concisely, one per line</li>
<li><code>gitlab</code>:  Print diagnostics in the JSON format expected by GitLab Code Quality reports</li>
<li><code>github</code>:  Print diagnostics in the format used by GitHub Actions workflow error annotations</li>
<li><code>junit</code>:  Print diagnostics as a JUnit-style XML report</li>
<li><code>sarif</code>:  Print diagnostics as a SARIF report</li>
</ul></dd><dt id="by-compile--require-native"><a href="#by-compile--require-native"><code>--require-native</code></a></dt><dd><p>Fail the build if <em>any</em> function is left to its interpreted definition, whatever the reason.</p>
<p>Stricter than <code>--no-any</code>, and a different question: <code>--no-any</code> asks whether the module is fully typed, this asks whether it compiles entirely.</p>
</dd><dt id="by-compile--source-root"><a href="#by-compile--source-root"><code>--source-root</code></a> <i>dir</i></dt><dd><p>a directory to resolve the project's modules from as one of its own, after the module roots its configuration or its layout gives: a source root, as an editor marks one. repeatable</p>
<p>a relative path is taken from the working directory, a directory that is already a module root keeps its place, and a path that is no directory is skipped with a warning. a root inside the project is laid out with it, so a program <code>by run</code> runs has it on its <code>PYTHONPATH</code> after the project's module roots. one outside it is not, and an import from it is reported as <code>shadowed-first-party-module</code>, or in <code>by repl</code>, which leaves it out, as unresolved. a wheel and the project's <code>api.lock</code> hold only what its own module roots do</p>
</dd><dt id="by-compile--runtime-raises-checks"><a href="#by-compile--runtime-raises-checks"><code>--runtime-raises-checks</code></a></dt><dd><p>wrap every function with a <code>raises</code> clause in a runtime guard that fails when it raises something the clause does not include</p>
</dd><dt id="by-compile--soundness"><a href="#by-compile--soundness"><code>--soundness</code></a> <i>spec</i></dt><dd><p>which runtime type-soundness checks to insert: <code>default</code>, <code>all</code> (adds the opt-in <code>parameters</code> entry checks), <code>none</code>, or a comma-separated subset of <code>generic-calls</code>, <code>projections</code>, <code>iterations</code>, <code>assignments</code>, <code>returns</code>, <code>arguments</code>, <code>parameters</code> [default: the project's <code>build.soundness</code> for <code>build</code> and <code>compile</code>, else <code>default</code>]</p>
</dd><dt id="by-compile--stamp"><a href="#by-compile--stamp"><code>--stamp</code></a> <i>name=value</i></dt><dd><p>supply a <code>build:</code> stamp, as <code>NAME=VALUE</code>. repeatable. overrides whatever this build could have worked out for itself, which is what a CI job that knows its own commit wants</p>
</dd><dt id="by-compile--verbose"><a href="#by-compile--verbose"><code>--verbose</code></a></dt><dd><p>Report every function that was not lowered natively, with the reason</p>
</dd></dl>

## by merge-driver

Merge a file as git's merge driver, which `by init --git-merge` sets up.

git runs it for each python, basedpython or `api.lock` file both sides of a merge changed, as `by merge-driver %O %A %B %L %P %S %X %Y`. It merges lines as git does, resolves the conflicts whose sides change different things, and adds or drops the imports the merged code needs. `api.lock` is generated, so a merge that changed it on both sides is left conflicted, with how to generate it again.

<h3 class="cli-reference">Usage</h3>

```
by merge-driver <BASE> <OURS> <THEIRS> <MARKER_SIZE> <PATH> [BASE_LABEL] [OURS_LABEL] [THEIRS_LABEL]
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-merge-driver--base"><a href="#by-merge-driver--base"><code>BASE</code></a></dt><dd><p>The common ancestor's version (<code>%O</code>)</p>
</dd><dt id="by-merge-driver--ours"><a href="#by-merge-driver--ours"><code>OURS</code></a></dt><dd><p>Our version, which the result is written over (<code>%A</code>)</p>
</dd><dt id="by-merge-driver--theirs"><a href="#by-merge-driver--theirs"><code>THEIRS</code></a></dt><dd><p>Their version (<code>%B</code>)</p>
</dd><dt id="by-merge-driver--marker_size"><a href="#by-merge-driver--marker_size"><code>MARKER_SIZE</code></a></dt><dd><p>The size of the conflict markers (<code>%L</code>)</p>
</dd><dt id="by-merge-driver--path"><a href="#by-merge-driver--path"><code>PATH</code></a></dt><dd><p>The path in the work tree the result is for (<code>%P</code>)</p>
</dd><dt id="by-merge-driver--base_label"><a href="#by-merge-driver--base_label"><code>BASE_LABEL</code></a></dt><dd><p>The common ancestor's conflict label (<code>%S</code>)</p>
</dd><dt id="by-merge-driver--ours_label"><a href="#by-merge-driver--ours_label"><code>OURS_LABEL</code></a></dt><dd><p>Our conflict label (<code>%X</code>)</p>
</dd><dt id="by-merge-driver--theirs_label"><a href="#by-merge-driver--theirs_label"><code>THEIRS_LABEL</code></a></dt><dd><p>Their conflict label (<code>%Y</code>)</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-merge-driver--help"><a href="#by-merge-driver--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd></dl>

## by generate-api-file

Generate an api lockfile (`api.lock`) summarising the public type-level surface of the project.

The file is one record per public symbol in a terse, line-oriented format. It is not meant to be parsed back into types — the goal is that any meaningful change to the public api shows up as a diff.

<h3 class="cli-reference">Usage</h3>

```
by generate-api-file [OPTIONS]
```

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-generate-api-file--help"><a href="#by-generate-api-file--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-generate-api-file--output"><a href="#by-generate-api-file--output"><code>--output</code></a>, <code>-o</code> <i>path</i></dt><dd><p>Where to write the lockfile. Defaults to <code>api.lock</code> in the project root</p>
</dd><dt id="by-generate-api-file--project"><a href="#by-generate-api-file--project"><code>--project</code></a> <i>project</i></dt><dd><p>Run the command within the given project directory</p>
</dd><dt id="by-generate-api-file--python"><a href="#by-generate-api-file--python"><code>--python</code></a>, <code>--venv</code> <i>path</i></dt><dd><p>Path to your project's Python environment or interpreter</p>
</dd><dt id="by-generate-api-file--python-version"><a href="#by-generate-api-file--python-version"><code>--python-version</code></a>, <code>--target-version</code> <i>version</i></dt><dd><p>Python version to generate the lockfile for, which its <code>#python:</code> header names. Defaults to the version the existing lockfile's header names, or the project's</p>
<p>Possible values:</p>
<ul>
<li><code>3.7</code></li>
<li><code>3.8</code></li>
<li><code>3.9</code></li>
<li><code>3.10</code></li>
<li><code>3.11</code></li>
<li><code>3.12</code></li>
<li><code>3.13</code></li>
<li><code>3.14</code></li>
<li><code>3.15</code></li>
</ul></dd><dt id="by-generate-api-file--stdout"><a href="#by-generate-api-file--stdout"><code>--stdout</code></a></dt><dd><p>Write the lockfile to stdout instead of a file</p>
</dd></dl>

## by transpile

Transpile a file to stdout, or a whole directory in place (reads stdin if no path given)

<h3 class="cli-reference">Usage</h3>

```
by transpile [OPTIONS] [FILE]
```

<h3 class="cli-reference">Arguments</h3>

<dl class="cli-reference"><dt id="by-transpile--file"><a href="#by-transpile--file"><code>FILE</code></a></dt><dd><p>file to transpile to stdout, or a directory to transpile in place (every <code>.by</code> → <code>.py</code> and <code>.byi</code> → <code>.pyi</code>, or the other way with <code>--reverse</code>)</p>
</dd></dl>

<h3 class="cli-reference">Options</h3>

<dl class="cli-reference"><dt id="by-transpile--help"><a href="#by-transpile--help"><code>--help</code></a>, <code>-h</code></dt><dd><p>Print help (see a summary with '-h')</p>
</dd><dt id="by-transpile--min-version"><a href="#by-transpile--min-version"><code>--min-version</code></a> <i>version</i></dt><dd><p>minimum Python version the output must run on [default: the project's configured python version]</p>
</dd><dt id="by-transpile--no-unique-loop-bindings"><a href="#by-transpile--no-unique-loop-bindings"><code>--no-unique-loop-bindings</code></a></dt><dd><p>leave a closure made inside a loop sharing the loop's one binding, as python does, instead of binding the values of the iteration it was made in</p>
</dd><dt id="by-transpile--overwrite"><a href="#by-transpile--overwrite"><code>--overwrite</code></a></dt><dd><p>in a directory, replace a file that already exists where the output of another is written, and holds something else. without this it is kept, and the file it is the output of is skipped</p>
</dd><dt id="by-transpile--reverse"><a href="#by-transpile--reverse"><code>--reverse</code></a></dt><dd><p>convert Python source into basedpython idioms (instead of the default by → py direction)</p>
</dd><dt id="by-transpile--source-root"><a href="#by-transpile--source-root"><code>--source-root</code></a> <i>dir</i></dt><dd><p>a directory to resolve the project's modules from as one of its own, after the module roots its configuration or its layout gives: a source root, as an editor marks one. repeatable</p>
<p>a relative path is taken from the working directory, a directory that is already a module root keeps its place, and a path that is no directory is skipped with a warning. a root inside the project is laid out with it, so a program <code>by run</code> runs has it on its <code>PYTHONPATH</code> after the project's module roots. one outside it is not, and an import from it is reported as <code>shadowed-first-party-module</code>, or in <code>by repl</code>, which leaves it out, as unresolved. a wheel and the project's <code>api.lock</code> hold only what its own module roots do</p>
</dd><dt id="by-transpile--runtime-raises-checks"><a href="#by-transpile--runtime-raises-checks"><code>--runtime-raises-checks</code></a></dt><dd><p>wrap every function with a <code>raises</code> clause in a runtime guard that fails when it raises something the clause does not include</p>
</dd><dt id="by-transpile--soundness"><a href="#by-transpile--soundness"><code>--soundness</code></a> <i>spec</i></dt><dd><p>which runtime type-soundness checks to insert: <code>default</code>, <code>all</code> (adds the opt-in <code>parameters</code> entry checks), <code>none</code>, or a comma-separated subset of <code>generic-calls</code>, <code>projections</code>, <code>iterations</code>, <code>assignments</code>, <code>returns</code>, <code>arguments</code>, <code>parameters</code> [default: the project's <code>build.soundness</code> for <code>build</code> and <code>compile</code>, else <code>default</code>]</p>
</dd><dt id="by-transpile--stamp"><a href="#by-transpile--stamp"><code>--stamp</code></a> <i>name=value</i></dt><dd><p>supply a <code>build:</code> stamp, as <code>NAME=VALUE</code>. repeatable. overrides whatever this build could have worked out for itself, which is what a CI job that knows its own commit wants</p>
</dd></dl>

## by help

Print this message or the help of the given subcommand(s)

<h3 class="cli-reference">Usage</h3>

```
by help [COMMAND]
```

