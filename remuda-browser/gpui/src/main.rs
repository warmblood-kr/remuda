fn main() {
    #[cfg(not(target_os = "android"))]
    remuda_browser::run();
}
