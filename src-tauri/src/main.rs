mod dns;
mod network;
mod privileged;

use network::Rule;
use std::env;

#[tauri::command]
fn inspect() -> network::Snapshot {
    network::snapshot()
}

#[tauri::command]
async fn save(rules: Vec<Rule>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || privileged::save(rules))
        .await
        .map_err(|error| error.to_string())?
}

fn main() {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("apply") => {
            let result = args
                .next()
                .ok_or("缺少规则".to_string())
                .and_then(|json| network::apply(&json));
            if let Err(error) = result {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        Some("lookup") => {
            match args
                .next()
                .ok_or("缺少域名".to_string())
                .and_then(|domain| network::lookup(&domain))
            {
                Ok(result) => println!("{result}"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            }
        }
        Some("refresh") => {
            if let Err(error) = network::refresh() {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        _ => tauri::Builder::default()
            .invoke_handler(tauri::generate_handler![inspect, save])
            .run(tauri::generate_context!())
            .expect("无法启动 Wi-Fi 直连"),
    }
}
