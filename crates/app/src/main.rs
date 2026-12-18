#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
fn init_wayland_app_id() {
    use slint::winit_030::winit::platform::wayland::WindowAttributesExtWayland;

    let _ = slint::BackendSelector::new()
        .backend_name("winit".into())
        .with_winit_window_attributes_hook(|attrs| attrs.with_name("shardnote", "shardnote"))
        .select();
}

fn main() {
    #[cfg(target_os = "linux")]
    init_wayland_app_id();

    if let Err(err) = shardnote_app::run() {
        eprintln!("ShardNote error: {err}");
        std::process::exit(1);
    }
}
