#[cfg(all(windows, target_arch = "x86_64"))]
fn main() {
    use diy_ime2_core::isolated_worker::package::execution_host::{Configuration, run};
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // Installer/preparation step: write the compiled official module next to
    // the configuration. The Host trusts it only while it is protected.
    if args.len() == 2 && args[0] == "--write-installed-code" {
        match diy_ime2_core::isolated_worker::package::execution_host::write_installed_code(
            std::path::Path::new(&args[1]),
        ) {
            Ok(path) => println!("{}", path.display()),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    let config = match args.as_slice() {
        [path] => Configuration::read(std::path::Path::new(path)),
        [mode, data] if mode == "--installed-ime" => std::env::current_exe()
            .map_err(|_| {
                diy_ime2_core::node::CoreError::new(
                    "external-config",
                    "Host executable unavailable",
                )
            })
            .and_then(|exe| {
                let data = std::path::Path::new(data);
                // #498: IME Hosts of different apps read identical prepared
                // indexes from one shared mapping.
                Configuration::share_prepared_indexes(data);
                Configuration::for_installed_ime(&exe, data)
            }),
        _ => Err(diy_ime2_core::node::CoreError::new(
            "external-config",
            "a fixed Host configuration or installed IME mode is required",
        )),
    };
    let result =
        config.and_then(|config| run(config, &format!("external-host-{}", std::process::id())));
    if let Err(error) = result {
        // Reserved for permission lock contention before Worker setup.
        let exit = if error.code == "permission-in-use" {
            75
        } else {
            1
        };
        eprintln!("{error}");
        std::process::exit(exit);
    }
}
#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("Windows x64 required");
    std::process::exit(1);
}
