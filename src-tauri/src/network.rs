use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Write,
    net::Ipv4Addr,
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::Path,
    process::Command,
};

pub const SERVICE: &str = "/Library/Application Support/WiFiDirect";
const HELPER: &str = "/Library/Application Support/WiFiDirect/helper";
const LABEL: &str = "com.patodo.wifi-direct";
const PLIST: &str = "/Library/LaunchDaemons/com.patodo.wifi-direct.plist";
const HOSTS: &str = "/private/etc/hosts";
const MARKER: &str = "# wifi-direct: com.patodo.wifi-direct";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Rule {
    domain: String,
    ip: Option<Ipv4Addr>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Uplink {
    interface: String,
    gateway: Ipv4Addr,
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    rules: Vec<Rule>,
    routes: BTreeMap<Ipv4Addr, Uplink>,
    errors: BTreeMap<String, String>,
    uplink: Option<Uplink>,
    #[serde(default)]
    resolved: BTreeMap<String, Vec<Ipv4Addr>>,
}

#[derive(Serialize)]
pub struct Snapshot {
    installed: bool,
    rules: Vec<Rule>,
    legacy: Vec<Rule>,
    errors: BTreeMap<String, String>,
    uplink: Option<Uplink>,
    applied_uplink: Option<Uplink>,
    resolved: BTreeMap<String, Vec<Ipv4Addr>>,
    status_error: Option<String>,
}

pub fn run(bin: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(bin)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("{bin}: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

pub fn validate(rules: &[Rule]) -> Result<(), String> {
    if rules.len() > 100 {
        return Err("最多保存 100 条规则".into());
    }
    let mut domains = BTreeSet::new();
    for rule in rules {
        let valid = rule.domain.len() <= 253
            && rule.domain.contains('.')
            && rule.domain.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            })
            && rule.domain.parse::<Ipv4Addr>().is_err();
        if !valid || !domains.insert(&rule.domain) {
            return Err(format!("域名无效或重复：{}", rule.domain));
        }
        if let Some(ip) = rule.ip.filter(|ip| !usable_ip(*ip)) {
            return Err(format!("IPv4 地址不可用：{ip}"));
        }
    }
    Ok(())
}

pub(super) fn usable_ip(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a != 0 && a < 224 && a != 127 && (a != 198 || (b != 18 && b != 19))
}

fn wifi() -> Option<Uplink> {
    let hardware = run("/usr/sbin/networksetup", &["-listallhardwareports"]).ok()?;
    let interface = hardware.lines().find_map(|line| {
        if line.trim() == "Hardware Port: Wi-Fi" {
            hardware
                .split_once(line)?
                .1
                .lines()
                .find_map(|line| line.strip_prefix("Device: "))
        } else {
            None
        }
    })?;
    let config = run("/sbin/ifconfig", &[interface]).ok()?;
    if !config.lines().any(|line| line.trim() == "status: active") {
        return None;
    }
    let gateway = run("/usr/sbin/ipconfig", &["getoption", interface, "router"])
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some(Uplink {
        interface: interface.into(),
        gateway,
    })
}

fn wifi_dns(interface: &str) -> Vec<Ipv4Addr> {
    let packet = run("/usr/sbin/ipconfig", &["getpacket", interface]).unwrap_or_default();
    dhcp_dns_servers(&packet)
}

fn dhcp_dns_servers(packet: &str) -> Vec<Ipv4Addr> {
    packet
        .lines()
        .find_map(|line| line.trim().strip_prefix("domain_name_server (ip_mult):"))
        .unwrap_or_default()
        .trim()
        .trim_matches(['{', '}'])
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(|value| value.parse().ok())
        .filter(|ip| usable_ip(*ip))
        .collect()
}

pub fn lookup(domain: &str) -> Result<String, String> {
    validate(&[Rule {
        domain: domain.into(),
        ip: None,
    }])?;
    let link = wifi().ok_or("当前没有可用的 Wi-Fi 网关")?;
    let servers = wifi_dns(&link.interface);
    let addresses = super::dns::lookup(&link.interface, &servers, domain)?;
    Ok(format!(
        "{} · DNS {:?} · {:?}",
        link.interface, servers, addresses
    ))
}

fn resolve_rules(
    rules: &[&Rule],
    link: &Uplink,
) -> BTreeMap<String, Result<BTreeSet<Ipv4Addr>, String>> {
    let servers = wifi_dns(&link.interface);
    let mut answers = BTreeMap::new();
    for batch in rules.chunks(8) {
        std::thread::scope(|scope| {
            let handles: Vec<_> = batch
                .iter()
                .map(|&rule| {
                    let servers = &servers;
                    (
                        rule,
                        scope.spawn(move || match rule.ip {
                            Some(ip) => Ok(BTreeSet::from([ip])),
                            None => super::dns::lookup(&link.interface, servers, &rule.domain),
                        }),
                    )
                })
                .collect();
            for (rule, handle) in handles {
                let result = handle.join().unwrap_or_else(|_| Err("DNS 查询异常".into()));
                answers.insert(rule.domain.clone(), result);
            }
        });
    }
    answers
}

fn state_path() -> String {
    format!("{SERVICE}/state.json")
}

fn read_state() -> Result<State, String> {
    match fs::read(state_path()) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| format!("无法读取已保存的规则：{e}"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e.to_string()),
    }
}

fn write_atomic(path: &str, bytes: &[u8], mode: u32) -> Result<(), String> {
    let target = Path::new(path);
    let temporary = target.with_extension(format!("wifi-direct-{}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|e| format!("{path}: {e}"))
}

fn store(state: &State) -> Result<(), String> {
    let path = state_path();
    let bytes = serde_json::to_vec(state).map_err(|e| e.to_string())?;
    if fs::read(&path).ok().as_deref() == Some(bytes.as_slice()) {
        return Ok(());
    }
    write_atomic(&path, &bytes, 0o644)
}

fn lock() -> Result<File, String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("更新直连规则需要管理员权限".into());
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(format!("{SERVICE}/lock"))
        .map_err(|e| e.to_string())?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(file)
}

fn exact_route(ip: Ipv4Addr) -> Result<Option<Uplink>, String> {
    let ip = ip.to_string();
    let output = match run("/sbin/route", &["-n", "get", &ip]) {
        Ok(output) => output,
        Err(error) if error.contains("not in table") || error.contains("No such process") => {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    parse_route(&ip, &output)
}

fn parse_route(ip: &str, output: &str) -> Result<Option<Uplink>, String> {
    let field = |key: &str| {
        output
            .lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(str::trim)
    };
    let is_host = field("flags:").is_some_and(|flags| {
        flags
            .trim_matches(['<', '>'])
            .split(',')
            .any(|flag| flag == "HOST")
    });
    let is_static = field("flags:").is_some_and(|flags| {
        flags
            .trim_matches(['<', '>'])
            .split(',')
            .any(|flag| flag == "STATIC")
    });
    if field("destination:") != Some(ip) || !is_host || !is_static {
        return Ok(None);
    }
    match (
        field("gateway:").and_then(|value| value.parse().ok()),
        field("interface:"),
    ) {
        (Some(gateway), Some(interface)) => Ok(Some(Uplink {
            gateway,
            interface: interface.into(),
        })),
        _ => Err("该 IP 已有其他静态路由".into()),
    }
}

fn route_op(action: &str, ip: Ipv4Addr, link: &Uplink) -> Result<(), String> {
    run(
        "/sbin/route",
        &[
            "-n",
            action,
            "-host",
            &ip.to_string(),
            &link.gateway.to_string(),
        ],
    )
    .map(|_| ())
}

fn legacy_line(line: &str) -> Option<Rule> {
    let (body, comment) = line.split_once('#')?;
    let tokens: Vec<_> = body.split_whitespace().collect();
    if tokens.as_slice() == ["1.94.73.140", "schematic.qyf.df2cloud.com"]
        && comment.trim() == "schematic-direct"
    {
        Some(Rule {
            domain: tokens[1].into(),
            ip: Some(tokens[0].parse().ok()?),
        })
    } else {
        None
    }
}

pub fn snapshot() -> Snapshot {
    let (state, status_error) = match read_state() {
        Ok(state) => (state, None),
        Err(error) => (State::default(), Some(error)),
    };
    Snapshot {
        installed: Path::new(PLIST).exists(),
        rules: state.rules,
        legacy: fs::read_to_string(HOSTS)
            .unwrap_or_default()
            .lines()
            .filter_map(legacy_line)
            .collect(),
        errors: state.errors,
        uplink: wifi(),
        applied_uplink: state.uplink,
        resolved: state.resolved,
        status_error,
    }
}

fn ensure_daemon() -> Result<(), String> {
    let definition = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{LABEL}</string>
<key>ProgramArguments</key><array><string>{HELPER}</string><string>refresh</string></array>
<key>RunAtLoad</key><true/>
<key>StartInterval</key><integer>10</integer>
</dict></plist>
"#
    );
    if !Path::new(PLIST).exists() {
        write_atomic(PLIST, definition.as_bytes(), 0o644)?;
    }
    if run("/bin/launchctl", &["print", &format!("system/{LABEL}")]).is_err() {
        run("/bin/launchctl", &["bootstrap", "system", PLIST])?;
    }
    Ok(())
}

pub fn apply(json: &str) -> Result<(), String> {
    let rules: Vec<Rule> = serde_json::from_str(json).map_err(|e| format!("规则格式错误：{e}"))?;
    validate(&rules)?;
    let _lock = lock()?;
    let mut state = read_state()?;
    ensure_daemon()?;
    state.rules = rules;
    store(&state)?;
    reconcile(state)
}

pub fn refresh() -> Result<(), String> {
    let _lock = lock()?;
    reconcile(read_state()?)
}

fn reconcile(mut state: State) -> Result<(), String> {
    let hosts = fs::read_to_string(HOSTS).map_err(|e| e.to_string())?;
    let mut kept = Vec::new();
    let mut legacy_ips = BTreeSet::new();
    let mut adopted_lines = BTreeMap::new();
    let mut manual_domains = BTreeSet::new();
    for original in hosts.split_inclusive('\n') {
        let line = original.trim_end_matches(['\r', '\n']);
        if line
            .split_once('#')
            .is_some_and(|(_, comment)| format!("#{}", comment.trim_end()) == MARKER)
        {
            continue;
        }
        if let Some(old) = legacy_line(line) {
            if state
                .rules
                .iter()
                .any(|rule| rule.domain == old.domain && (rule.ip.is_none() || rule.ip == old.ip))
            {
                let ip = old.ip.expect("legacy rule has a fixed IP");
                legacy_ips.insert(ip);
                adopted_lines.insert(old.domain, (original, ip));
                continue;
            }
        }
        if let Some((_, names)) = line
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .split_once(char::is_whitespace)
        {
            manual_domains.extend(
                names
                    .split_whitespace()
                    .map(|domain| domain.to_ascii_lowercase()),
            );
        }
        kept.push(original.to_string());
    }

    let current = wifi();
    let active_rules: Vec<_> = state
        .rules
        .iter()
        .filter(|rule| !manual_domains.contains(&rule.domain))
        .collect();
    let mut answers = match current.as_ref() {
        Some(link) => resolve_rules(&active_rules, link),
        None => BTreeMap::new(),
    };
    if current.is_some() && wifi() != current {
        return Err("查询期间 Wi-Fi 已切换，后台会重新尝试".into());
    }
    state.uplink = current;
    state.errors.clear();
    state.resolved.clear();
    let desired: BTreeSet<_> = answers
        .values()
        .filter_map(|answer| answer.as_ref().ok())
        .flatten()
        .copied()
        .collect();
    let mut failures = BTreeMap::new();
    for (&ip, old) in &state.routes.clone() {
        if desired.contains(&ip) && state.uplink.as_ref() == Some(old) {
            continue;
        }
        match exact_route(ip).and_then(|current| {
            if current.as_ref() == Some(old) {
                route_op("delete", ip, old)?;
            }
            Ok(())
        }) {
            Ok(()) => {
                state.routes.remove(&ip);
            }
            Err(error) => {
                failures.insert(ip, error);
            }
        }
    }

    let mut ready = BTreeSet::new();
    if let Some(link) = state.uplink.clone() {
        for ip in desired {
            if failures.contains_key(&ip) {
                continue;
            }
            let result = (|| {
                let current = exact_route(ip)?;
                if current.as_ref() == Some(&link) {
                    if state.routes.get(&ip) == Some(&link) || legacy_ips.contains(&ip) {
                        state.routes.insert(ip, link.clone());
                        return Ok(());
                    }
                    return Err("该 IP 已有静态路由，请先处理原有路由".to_string());
                }
                let action = if let Some(previous) = current {
                    if !legacy_ips.contains(&ip)
                        || previous.interface != link.interface
                        || previous.gateway != Ipv4Addr::new(192, 168, 0, 1)
                    {
                        return Err("该 IP 已有其他静态路由，请先处理原有路由".to_string());
                    }
                    "change"
                } else {
                    "add"
                };
                state.routes.insert(ip, link.clone());
                store(&state)?;
                if let Err(error) = route_op(action, ip, &link) {
                    state.routes.remove(&ip);
                    return Err(error);
                }
                if exact_route(ip)?.as_ref() != Some(&link) {
                    return Err("系统路由没有使用预期的 Wi-Fi 网关和接口".into());
                }
                Ok(())
            })();
            match result {
                Ok(()) => {
                    ready.insert(ip);
                }
                Err(error) => {
                    failures.insert(ip, error);
                }
            }
        }
    }

    let mut cleanup_error = None;
    for rule in &state.rules {
        let result = if manual_domains.contains(&rule.domain) {
            Err("hosts 中已有这个域名，请先处理原有记录".into())
        } else {
            answers
                .remove(&rule.domain)
                .unwrap_or_else(|| Err("当前没有可用的 Wi-Fi 网关".into()))
        };
        let result = result.and_then(|ips| {
            let usable: Vec<_> = ips.intersection(&ready).copied().collect();
            if usable.is_empty() {
                return Err(ips
                    .iter()
                    .find_map(|ip| failures.get(ip))
                    .cloned()
                    .unwrap_or_else(|| "没有可用的 Wi-Fi 路由".into()));
            }
            Ok(usable)
        });
        match result {
            Ok(ips) => {
                for ip in &ips {
                    append_hosts_line(&mut kept, format!("{ip}\t{}\t{MARKER}\n", rule.domain));
                }
                state.resolved.insert(rule.domain.clone(), ips);
                if let Some((_, old_ip)) = adopted_lines.get(&rule.domain) {
                    if !ready.contains(old_ip) {
                        if let Err(error) = retire_legacy_route(*old_ip, state.uplink.as_ref()) {
                            cleanup_error = Some(error);
                        }
                    }
                }
            }
            Err(message) => {
                if let Some((line, _)) = adopted_lines.get(&rule.domain) {
                    append_hosts_line(&mut kept, line.to_string());
                }
                state.errors.insert(rule.domain.clone(), message);
            }
        }
    }
    if let Some(error) = cleanup_error {
        state
            .errors
            .insert(String::new(), format!("移除旧路由失败：{error}"));
    }
    if let Some(error) = failures.values().next() {
        if state.errors.is_empty() {
            state
                .errors
                .insert(String::new(), format!("移除旧路由失败：{error}"));
        }
    }
    let next_hosts = kept.concat();
    if next_hosts != hosts {
        write_atomic(HOSTS, next_hosts.as_bytes(), 0o644)?;
        let _ = run("/usr/bin/dscacheutil", &["-flushcache"]);
        let _ = run("/usr/bin/killall", &["-HUP", "mDNSResponder"]);
    }
    store(&state)
}

fn append_hosts_line(lines: &mut Vec<String>, line: String) {
    if lines
        .last()
        .is_some_and(|previous| !previous.ends_with('\n'))
    {
        lines.push("\n".into());
    }
    lines.push(line);
}

fn retire_legacy_route(ip: Ipv4Addr, wifi: Option<&Uplink>) -> Result<(), String> {
    if let (Some(old), Some(wifi)) = (exact_route(ip)?, wifi) {
        if old.interface == wifi.interface
            && (old.gateway == Ipv4Addr::new(192, 168, 0, 1) || old.gateway == wifi.gateway)
        {
            route_op("delete", ip, &old)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_all_dns_servers_from_the_wifi_lease() {
        let packet = "router (ip_mult): {172.18.0.1}\ndomain_name_server (ip_mult): {120.80.88.88, 223.5.5.5}";
        assert_eq!(
            dhcp_dns_servers(packet),
            [Ipv4Addr::new(120, 80, 88, 88), Ipv4Addr::new(223, 5, 5, 5),]
        );
    }

    #[test]
    fn accepts_manual_and_automatic_rules_from_disk() {
        let rules: Vec<Rule> = serde_json::from_str(
            r#"[
            {"domain":"manual.example.com","ip":"1.94.73.140"},
            {"domain":"automatic.example.com"},
            {"domain":"other.example.com","ip":null}
        ]"#,
        )
        .unwrap();
        validate(&rules).unwrap();
        assert_eq!(rules[0].ip, Some(Ipv4Addr::new(1, 94, 73, 140)));
        assert_eq!(rules[1].ip, None);
        assert_eq!(rules[2].ip, None);
    }

    #[test]
    fn reads_the_existing_static_route() {
        let route = "route to: 1.94.73.140\n destination: 1.94.73.140\n gateway: 192.168.0.1\n interface: en0\n flags: <UP,GATEWAY,HOST,DONE,STATIC>";
        let link = parse_route("1.94.73.140", route).unwrap().unwrap();
        assert_eq!(link.interface, "en0");
        assert_eq!(link.gateway, Ipv4Addr::new(192, 168, 0, 1));
    }

    #[test]
    fn ignores_vpn_default_and_cached_routes() {
        let default = "route to: 1.94.73.140\n destination: default\n interface: utun4\n flags: <UP,DONE,CLONING,STATIC,GLOBAL>";
        let cached = "route to: 1.94.73.140\n destination: 1.94.73.140\n interface: utun4\n flags: <UP,HOST,DONE,WASCLONED>";
        assert_eq!(parse_route("1.94.73.140", default).unwrap(), None);
        assert_eq!(parse_route("1.94.73.140", cached).unwrap(), None);
    }

    #[test]
    fn recognizes_only_the_known_legacy_hosts_entry() {
        assert!(legacy_line("1.94.73.140 schematic.qyf.df2cloud.com # schematic-direct").is_some());
        assert!(
            legacy_line("1.94.73.140 schemactic.qyf.df2cloud.com # schematic-direct").is_none()
        );
    }
}
