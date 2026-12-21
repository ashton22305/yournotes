fn main() {
    // sqlx::migrate! embeds these files at compile time.
    println!("cargo:rerun-if-changed=../../migrations");
}
