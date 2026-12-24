fn main() {
    let args: Vec<String> = std::env::args().collect();
    let format = match args[1].as_str() {
        "vst3" => ruaudacity_plugin_host::PluginFormat::Vst3,
        "clap" => ruaudacity_plugin_host::PluginFormat::Clap,
        "lv2" => ruaudacity_plugin_host::PluginFormat::Lv2,
        "ladspa" => ruaudacity_plugin_host::PluginFormat::Ladspa,
        _ => ruaudacity_plugin_host::PluginFormat::Vst2,
    };
    eprintln!("enumerating {} {:?}", args[2], format);
    match ruaudacity_plugin_host::enumerate_path(std::path::Path::new(&args[2]), format) {
        Ok(plugins) => {
            println!("{} plugins", plugins.len());
            for p in plugins.iter().take(5) {
                println!("{} {}", p.name, p.unique_id);
            }
            if let Some(q) = args.get(3) {
                let plugin = ruaudacity_plugin_host::find_plugin(&plugins, q)
                    .expect("not found")
                    .clone();
                eprintln!("describing {}", plugin.name);
                let d = ruaudacity_plugin_host::describe_plugin(&plugin).unwrap();
                println!("{} params", d.parameters.len());
                for p in d.parameters.iter().take(10) {
                    println!(
                        "  {} = {} ({}..={} {})",
                        p.name, p.default, p.min, p.max, p.units
                    );
                }
            }
        }
        Err(e) => println!("error: {e}"),
    }
}
