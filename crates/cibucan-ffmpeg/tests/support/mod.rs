//! What the tests that run the stand-in share.

/// The stand-in put at `program`: a link where there are links, since a program copied while another thread starts a
/// process can be held open by that process and refused when run.
#[cfg(unix)]
pub fn place(standin: &str, program: &std::path::Path) {
    std::os::unix::fs::symlink(standin, program).expect("the stand-in linked");
}

#[cfg(not(unix))]
pub fn place(standin: &str, program: &std::path::Path) {
    std::fs::copy(standin, program).expect("the stand-in copied");
}
