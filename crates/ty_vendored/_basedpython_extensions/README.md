The `build.rs` packages the stubs in this directory as the vendored
`_basedpython_extensions` package under `vendor/typeshed/stdlib`. They declare what the
checker itself needs whether or not anything is installed: the types it infers on its own
(`Character`, `LiteralRange`, `UnsafeUnion`, `Overlapping`, `Unknown`), the names a `.by`
file uses without importing them, and the prelude. Nothing imports this module. The public
`basedpython_extensions` module is the `basedpython-extensions` distribution in
`python/basedpython-extensions`, whose definitions the checker reads as these.
