//! 语言文件是编译时读进来的（`rust_i18n::i18n!`），改了语言文件要重新编译这个 crate。
fn main() {
    println!("cargo:rerun-if-changed=locales");
}
