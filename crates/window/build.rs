//! Gives the Windows program its icon. The window library looks for number 1.

fn main() {
    println!("cargo:rerun-if-changed=../../packaging/windows/mustercode.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon_with_id("../../packaging/windows/mustercode.ico", "1")
        .compile()
        .expect("the Windows SDK's resource compiler works");
}
