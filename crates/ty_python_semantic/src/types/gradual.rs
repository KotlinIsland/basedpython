//! basedpython: which spellings a module reads as gradual
//!
//! The typing spec reads several forms as gradual that never say so. `Callable[..., R]` accepts
//! any call, `*args: Any, **kwargs: Any` means the same as `...`, and `tuple[Any, ...]` has any
//! length a use of it needs. A `.by` or `.byi` file, and a python file under `analysis.explicit-gradual`,
//! reads each of these as what it spells, and only `Any` itself is gradual.
//!
//! The module that writes a type decides how it is read, so one signature means the same thing to
//! every module that calls it.

use ruff_db::files::File;

use crate::Db;

/// How a module reads the forms that the typing spec gives a gradual meaning to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GradualReading {
    /// the meaning the typing spec gives them
    Spec,
    /// only what is written as gradual is gradual
    Explicit,
}

impl GradualReading {
    pub(crate) fn of(db: &dyn Db, file: File) -> Self {
        let explicit =
            file.source_type(db).is_basedpython() || db.analysis_settings(file).explicit_gradual;
        if explicit { Self::Explicit } else { Self::Spec }
    }

    pub(crate) const fn is_explicit(self) -> bool {
        matches!(self, Self::Explicit)
    }
}
