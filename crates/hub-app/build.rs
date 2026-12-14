include!("../../tools/build/exe_icon.rs");

fn main() {
    embed_exe_icon();
    let ui = std::path::PathBuf::from("ui/app.slint");
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config(ui, config).expect("slint compile");
}
