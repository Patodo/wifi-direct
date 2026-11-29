use hickory_proto::{
    op::{Message, MessageType, Query, ResponseCode},
    rr::{Name, RData, RecordType},
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::BTreeSet,
    ffi::CString,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket},
    os::fd::AsRawFd,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(2);

fn socket(interface: &str, protocol: Protocol, kind: Type) -> io::Result<Socket> {
    let socket = Socket::new(Domain::IPV4, kind, Some(protocol))?;
    let interface = CString::new(interface)?;
    let index = unsafe { libc::if_nametoindex(interface.as_ptr()) };
    if index == 0 {
        return Err(io::Error::last_os_error());
    }
    // A scoped socket uses Wi-Fi's routing table even when the VPN owns the default route.
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_BOUND_IF,
            (&index as *const libc::c_uint).cast(),
            std::mem::size_of_val(&index) as libc::socklen_t,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    Ok(socket)
}

fn exchange(interface: &str, server: Ipv4Addr, query: &Message) -> Result<Message, String> {
    let addr = SocketAddrV4::new(server, 53).into();
    let data = query.to_vec().map_err(|error| error.to_string())?;
    let udp = || -> io::Result<Vec<u8>> {
        let socket = socket(interface, Protocol::UDP, Type::DGRAM)?;
        socket.connect(&addr)?;
        let udp: UdpSocket = socket.into();
        udp.send(&data)?;
        let mut buffer = vec![0; 4096];
        let size = udp.recv(&mut buffer)?;
        buffer.truncate(size);
        Ok(buffer)
    };
    let tcp = || -> io::Result<Vec<u8>> {
        let socket = socket(interface, Protocol::TCP, Type::STREAM)?;
        socket.connect_timeout(&addr, TIMEOUT)?;
        let mut tcp: TcpStream = socket.into();
        tcp.write_all(&(data.len() as u16).to_be_bytes())?;
        tcp.write_all(&data)?;
        let mut length = [0; 2];
        tcp.read_exact(&mut length)?;
        let mut buffer = vec![0; u16::from_be_bytes(length) as usize];
        tcp.read_exact(&mut buffer)?;
        Ok(buffer)
    };
    let decode = |buffer: &[u8]| -> Result<Message, String> {
        let response = Message::from_vec(buffer).map_err(|error| error.to_string())?;
        if response.message_type() != MessageType::Response
            || response.id() != query.id()
            || response.queries() != query.queries()
        {
            return Err("DNS 响应与查询不匹配".into());
        }
        Ok(response)
    };
    let buffer = udp().map_err(|error| error.to_string())?;
    // A truncated answer can end mid-record. Read the TC bit before trying to decode it.
    if buffer.get(2).is_some_and(|flags| flags & 2 != 0) {
        let buffer = tcp().map_err(|error| error.to_string())?;
        return decode(&buffer);
    }
    decode(&buffer)
}

fn addresses(
    name: &Name,
    response: &Message,
) -> Result<(BTreeSet<Ipv4Addr>, Option<Name>), String> {
    if response.response_code() != ResponseCode::NoError {
        return Err(format!("DNS 返回 {}", response.response_code()));
    }
    let mut target = name.clone();
    let mut seen = BTreeSet::new();
    while seen.insert(target.clone()) {
        let records = response
            .answers()
            .iter()
            .filter(|record| record.name() == &target);
        let mut ips = BTreeSet::new();
        let mut alias = None;
        for record in records {
            match record.data() {
                RData::A(address) if super::network::usable_ip(address.0) => {
                    ips.insert(address.0);
                }
                RData::CNAME(name) => alias = Some(name.0.clone()),
                _ => {}
            }
        }
        if !ips.is_empty() {
            return Ok((ips, None));
        }
        match alias {
            Some(name) => target = name,
            None => return Ok((ips, (target != *name).then_some(target))),
        }
    }
    Err("DNS 别名出现循环".into())
}

pub fn lookup(
    interface: &str,
    servers: &[Ipv4Addr],
    domain: &str,
) -> Result<BTreeSet<Ipv4Addr>, String> {
    let name = Name::from_ascii(format!("{domain}.")).map_err(|error| error.to_string())?;
    let mut last_error = "Wi-Fi 没有提供 IPv4 DNS 服务器".to_string();
    for &server in servers {
        match query_server(interface, server, name.clone()) {
            Ok(ips) => return Ok(ips),
            Err(error) => last_error = format!("{server}：{error}"),
        }
    }
    Err(format!("Wi-Fi 无法解析真实 IPv4（{last_error}）"))
}

fn query_server(
    interface: &str,
    server: Ipv4Addr,
    mut name: Name,
) -> Result<BTreeSet<Ipv4Addr>, String> {
    let mut seen = BTreeSet::new();
    for _ in 0..8 {
        if !seen.insert(name.clone()) {
            break;
        }
        let mut query = Message::new();
        query
            .set_id(unsafe { libc::arc4random() } as u16)
            .set_recursion_desired(true)
            .add_query(Query::query(name.clone(), RecordType::A));
        let response = exchange(interface, server, &query)?;
        let (ips, alias) = addresses(&name, &response)?;
        if !ips.is_empty() {
            return Ok(ips);
        }
        name = alias.ok_or("未返回可用的 IPv4")?;
    }
    Err("DNS 别名链过长或出现循环".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_proto::rr::{
        rdata::{A, CNAME},
        Record,
    };

    #[test]
    fn takes_only_addresses_for_the_requested_alias_and_filters_vpn_addresses() {
        let name = Name::from_ascii("app.example.com.").unwrap();
        let alias = Name::from_ascii("edge.example.com.").unwrap();
        let mut response = Message::new();
        response
            .add_answer(Record::from_rdata(
                name.clone(),
                30,
                RData::CNAME(CNAME(alias.clone())),
            ))
            .add_answer(Record::from_rdata(
                alias.clone(),
                30,
                RData::A(A::new(198, 18, 1, 188)),
            ))
            .add_answer(Record::from_rdata(
                alias.clone(),
                30,
                RData::A(A::new(198, 19, 1, 5)),
            ))
            .add_answer(Record::from_rdata(
                alias,
                30,
                RData::A(A::new(1, 94, 73, 140)),
            ))
            .add_answer(Record::from_rdata(
                Name::from_ascii("other.example.com.").unwrap(),
                30,
                RData::A(A::new(8, 8, 8, 8)),
            ));
        assert_eq!(
            addresses(&name, &response).unwrap().0,
            BTreeSet::from([Ipv4Addr::new(1, 94, 73, 140)])
        );
    }
}
