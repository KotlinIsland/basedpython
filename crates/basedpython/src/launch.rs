//! how the `buff` launcher hands its command line to `by`

/// The argument `buff` puts first when it runs `by`: `by` then runs buff on the arguments
/// after it, the first of them being the name `buff` was run as.
pub(crate) const RUN_BUFF: &str = "--run-buff";
