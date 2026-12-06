use std::{env, fs, process};

use openjoc_hrtf_distribution::{pack_ojhrtf, restore_ojhrtf};

fn main() {
    let mut args = env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let result = match command.as_str() {
        "pack" => pack(&args.collect::<Vec<_>>()),
        "restore" => restore(&args.collect::<Vec<_>>()),
        _ => Err("usage: pack-hrtf-distribution pack INPUT.ojhrtf OUTPUT.bin | restore INPUT.bin OUTPUT.ojhrtf".into()),
    };
    if let Err(error) = result {
        eprintln!("pack-hrtf-distribution: {error}");
        process::exit(1);
    }
}

fn pack(args: &[String]) -> Result<(), String> {
    if args.len() != 2 {
        return Err("usage: pack-hrtf-distribution pack INPUT.ojhrtf OUTPUT.bin".into());
    }
    let original =
        fs::read(&args[0]).map_err(|error| format!("failed to read {}: {error}", args[0]))?;
    let packed = pack_ojhrtf(&original)?;
    if let Some(parent) = std::path::Path::new(&args[1]).parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    fs::write(&args[1], packed).map_err(|error| format!("failed to write {}: {error}", args[1]))
}

fn restore(args: &[String]) -> Result<(), String> {
    if args.len() != 2 {
        return Err("usage: pack-hrtf-distribution restore INPUT.bin OUTPUT.ojhrtf".into());
    }
    let packed =
        fs::read(&args[0]).map_err(|error| format!("failed to read {}: {error}", args[0]))?;
    let restored = restore_ojhrtf(&packed)?;
    if let Some(parent) = std::path::Path::new(&args[1]).parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create {}: {error}", parent.display()))?;
    }
    fs::write(&args[1], restored).map_err(|error| format!("failed to write {}: {error}", args[1]))
}
