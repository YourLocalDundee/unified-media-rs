//! The migrations are compiled in; without this a new one is not noticed by a build that has an
//! old copy cached.
fn main() {
    println!("cargo:rerun-if-changed=../../migrations");
}
