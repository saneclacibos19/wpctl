use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use crate::sys;
use crate::util::{log, Paths};

pub fn read_labels(paths: &Paths) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Ok(text) = fs::read_to_string(paths.labels()) {
        for line in text.lines() {
            if let Some((p, l)) = line.split_once('\t') {
                map.insert(p.to_string(), l.to_string());
            }
        }
    }
    map
}

pub fn ensure(paths: &Paths, user: i32) -> Result<usize, String> {
    let pkgs = sys::launchers(user)?;
    let apks: BTreeMap<String, String> = sys::apk_map(user)?.into_iter().collect();
    let icons = paths.icons();
    fs::create_dir_all(&icons).map_err(|e| e.to_string())?;
    let dex = paths.dex();
    if !dex.exists() {
        return Err("icons.dex отсутствует".into());
    }
    let input: Vec<(String, String)> = pkgs
        .iter()
        .filter_map(|p| apks.get(p).map(|a| (p.clone(), a.clone())))
        .filter(|(p, _)| !icons.join(format!("{}.png", p)).exists())
        .collect();
    if input.is_empty() {
        return Ok(0);
    }
    let input_path = paths.data.join("icons.input");
    let body: String = input.iter().map(|(p, a)| format!("{}\t{}\n", p, a)).collect();
    fs::write(&input_path, body).map_err(|e| e.to_string())?;
    let o = Command::new("/system/bin/app_process")
        .arg("/system/bin")
        .arg("wpk.IconDump")
        .arg(&input_path)
        .arg(&icons)
        .env("CLASSPATH", &dex)
        .output()
        .map_err(|e| format!("app_process: {}", e))?;
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    if !err.is_empty() {
        log(paths, &format!("icons: {}", err.lines().take(3).collect::<Vec<_>>().join("; ")));
    }
    if !o.status.success() {
        log(paths, &format!("icons: {}", err));
        return Err(format!("не удалось получить иконки: {}", err));
    }
    let _ = fs::set_permissions(&icons, fs::Permissions::from_mode(0o755));
    for (pkg, _) in &input {
        let _ = fs::set_permissions(icons.join(format!("{}.png", pkg)), fs::Permissions::from_mode(0o644));
    }
    let fresh = icons.join("labels.tsv");
    if fresh.exists() {
        let mut labels = read_labels(paths);
        if let Ok(text) = fs::read_to_string(&fresh) {
            for line in text.lines() {
                if let Some((p, l)) = line.split_once('\t') {
                    labels.insert(p.to_string(), l.to_string());
                }
            }
        }
        fs::create_dir_all(paths.webroot().join("cache")).map_err(|e| e.to_string())?;
        let mut text = String::new();
        for (p, l) in labels {
            text.push_str(&p);
            text.push('\t');
            text.push_str(&l);
            text.push('\n');
        }
        let _ = fs::write(paths.labels(), &text);
        let _ = fs::set_permissions(paths.labels(), fs::Permissions::from_mode(0o644));
        let _ = fs::remove_file(&fresh);
    }
    let _ = fs::remove_file(&input_path);
    Ok(input.len())
}
