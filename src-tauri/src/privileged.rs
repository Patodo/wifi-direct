use crate::network::{self, run, Rule, SERVICE};
use std::env;

fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn save(rules: Vec<Rule>) -> Result<(), String> {
    network::validate(&rules)?;
    let json = quote(&serde_json::to_string(&rules).map_err(|e| e.to_string())?);
    let source = env::current_exe().map_err(|e| e.to_string())?;
    let source = quote(source.to_str().ok_or("无法读取应用路径")?);
    let service = quote(SERVICE);
    let command = format!(
        "/usr/bin/install -d -o root -g wheel -m 755 {service} || exit 1; \
         if ! /usr/bin/cmp -s {source} {service}/helper; then \
         /usr/bin/install -S -o root -g wheel -m 755 {source} {service}/helper || exit 1; fi; \
         exec {service}/helper apply {json}"
    );
    run(
        "/usr/bin/osascript",
        &[
            "-e",
            "on run argv",
            "-e",
            "do shell script (item 1 of argv) with administrator privileges",
            "-e",
            "end run",
            "--",
            &command,
        ],
    )?;
    Ok(())
}
