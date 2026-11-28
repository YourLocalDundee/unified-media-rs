//! um-library: the library itself — finding media files, giving each a row, and matching rows to
//! TMDB.
//!
//! [`parser`] reads a file name, [`scanner`] walks the media roots and adds what has no row yet,
//! and [`enricher`] fills in TMDB's metadata. The admin "scan" button runs all three, and the media
//! service runs the scan on a timer so new files appear without anyone asking.

pub mod enricher;
pub mod parser;
pub mod scanner;
