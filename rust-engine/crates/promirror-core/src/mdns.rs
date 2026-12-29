//! Pure-Rust RFC 6762 (mDNS) & RFC 6763 (DNS-SD) wire codec and query classifier for AirPlay.
//!
//! Shared by both the 64-bit native AirPlay stack and the 32-bit AirPlay bridge fallback so that
//! ProMirror advertises `_airplay._tcp.local` and `_raop._tcp.local` reliably even on Windows
//! machines without Apple Bonjour Service installed (including Portable mode).

use std::net::Ipv4Addr;

pub const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;

/// RFC 6762 Section 10: shared PTR records use 4500 s (75 min); unique SRV/TXT/A use 120 s.
pub const TTL_SHARED_PTR: u32 = 4500;
pub const TTL_UNIQUE_RECORD: u32 = 120;

const CLASS_IN: u16 = 0x0001;
/// RFC 6762 Section 10.2 cache-flush bit (set only on unique records: SRV, TXT, A).
const CLASS_IN_CACHE_FLUSH: u16 = 0x8001;
/// RFC 6762 Section 5.4 QU (Unicast-Response requested) bit in DNS question QCLASS.
const QCLASS_UNICAST_RESPONSE: u16 = 0x8000;

/// Service parameters required to build RFC 6762/6763 AirPlay + RAOP announcements.
#[derive(Debug, Clone)]
pub struct MdnsServiceSpec {
    pub service_name: String,
    pub raop_instance: String,
    pub host_label: String,
    pub airplay_port: u16,
    pub raop_port: u16,
    pub airplay_txt: Vec<u8>,
    pub raop_txt: Vec<u8>,
}

/// How the responder should answer an incoming mDNS packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QueryReply {
    /// Reply via multicast (`224.0.0.251:5353`), standard QM query.
    pub multicast: bool,
    /// Reply directly via unicast to the sender's IP:port (QU bit set or legacy non-5353 port).
    pub unicast: bool,
}

impl QueryReply {
    pub fn should_reply(self) -> bool {
        self.multicast || self.unicast
    }
}

/// Encodes DNS-SD `key=value` TXT entries into length-prefixed wire bytes.
pub fn encode_txt_records<S: AsRef<str>>(entries: &[S]) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    for e in entries {
        let b = e.as_ref().as_bytes();
        if !b.is_empty() && b.len() <= 255 {
            out.push(b.len() as u8);
            out.extend_from_slice(b);
        }
    }
    if out.is_empty() {
        out.push(0);
    }
    out
}

fn dns_encode_name(labels: &[&str], out: &mut Vec<u8>) {
    for label in labels {
        let b = label.as_bytes();
        let len = b.len().min(63);
        out.push(len as u8);
        out.extend_from_slice(&b[..len]);
    }
    out.push(0);
}

fn dns_push_rr(
    out: &mut Vec<u8>,
    name_labels: &[&str],
    rtype: u16,
    rclass: u16,
    ttl: u32,
    rdata: &[u8],
) {
    dns_encode_name(name_labels, out);
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&rclass.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

/// Builds an authoritative RFC 6762 mDNS response packet advertising `_airplay._tcp.local`,
/// `_raop._tcp.local`, their `SRV` + `TXT` records, and the host `A` record for `ipv4`.
///
/// When `goodbye` is `true`, every record carries `TTL = 0` so iOS Control Center immediately
/// evicts the cached entry on shutdown or network change.
pub fn build_announcement(spec: &MdnsServiceSpec, ipv4: Ipv4Addr, goodbye: bool) -> Vec<u8> {
    let ptr_ttl = if goodbye { 0 } else { TTL_SHARED_PTR };
    let unique_ttl = if goodbye { 0 } else { TTL_UNIQUE_RECORD };

    let mut pkt = Vec::with_capacity(1024);
    // DNS Header: ID=0, Flags=0x8400 (Response | Authoritative), QDCOUNT=0, ANCOUNT=9, NS=0, AR=0
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0x8400u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&9u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());

    let mut rdata = Vec::with_capacity(128);

    // 1. PTR _services._dns-sd._udp.local -> _airplay._tcp.local
    dns_encode_name(&["_airplay", "_tcp", "local"], &mut rdata);
    dns_push_rr(
        &mut pkt,
        &["_services", "_dns-sd", "_udp", "local"],
        12,
        CLASS_IN,
        ptr_ttl,
        &rdata,
    );

    // 2. PTR _services._dns-sd._udp.local -> _raop._tcp.local
    rdata.clear();
    dns_encode_name(&["_raop", "_tcp", "local"], &mut rdata);
    dns_push_rr(
        &mut pkt,
        &["_services", "_dns-sd", "_udp", "local"],
        12,
        CLASS_IN,
        ptr_ttl,
        &rdata,
    );

    // 3. PTR _airplay._tcp.local -> <name>._airplay._tcp.local
    rdata.clear();
    dns_encode_name(&[spec.service_name.as_str(), "_airplay", "_tcp", "local"], &mut rdata);
    dns_push_rr(&mut pkt, &["_airplay", "_tcp", "local"], 12, CLASS_IN, ptr_ttl, &rdata);

    // 4. PTR _raop._tcp.local -> <MAC>@<name>._raop._tcp.local
    rdata.clear();
    dns_encode_name(&[spec.raop_instance.as_str(), "_raop", "_tcp", "local"], &mut rdata);
    dns_push_rr(&mut pkt, &["_raop", "_tcp", "local"], 12, CLASS_IN, ptr_ttl, &rdata);

    // 5. SRV <name>._airplay._tcp.local -> <host>.local:airplay_port
    rdata.clear();
    rdata.extend_from_slice(&0u16.to_be_bytes()); // priority
    rdata.extend_from_slice(&0u16.to_be_bytes()); // weight
    rdata.extend_from_slice(&spec.airplay_port.to_be_bytes());
    dns_encode_name(&[spec.host_label.as_str(), "local"], &mut rdata);
    dns_push_rr(
        &mut pkt,
        &[spec.service_name.as_str(), "_airplay", "_tcp", "local"],
        33,
        CLASS_IN_CACHE_FLUSH,
        unique_ttl,
        &rdata,
    );

    // 6. TXT <name>._airplay._tcp.local
    dns_push_rr(
        &mut pkt,
        &[spec.service_name.as_str(), "_airplay", "_tcp", "local"],
        16,
        CLASS_IN_CACHE_FLUSH,
        unique_ttl,
        &spec.airplay_txt,
    );

    // 7. SRV <MAC>@<name>._raop._tcp.local -> <host>.local:raop_port
    rdata.clear();
    rdata.extend_from_slice(&0u16.to_be_bytes());
    rdata.extend_from_slice(&0u16.to_be_bytes());
    rdata.extend_from_slice(&spec.raop_port.to_be_bytes());
    dns_encode_name(&[spec.host_label.as_str(), "local"], &mut rdata);
    dns_push_rr(
        &mut pkt,
        &[spec.raop_instance.as_str(), "_raop", "_tcp", "local"],
        33,
        CLASS_IN_CACHE_FLUSH,
        unique_ttl,
        &rdata,
    );

    // 8. TXT <MAC>@<name>._raop._tcp.local
    dns_push_rr(
        &mut pkt,
        &[spec.raop_instance.as_str(), "_raop", "_tcp", "local"],
        16,
        CLASS_IN_CACHE_FLUSH,
        unique_ttl,
        &spec.raop_txt,
    );

    // 9. A <host>.local -> ipv4
    dns_push_rr(
        &mut pkt,
        &[spec.host_label.as_str(), "local"],
        1,
        CLASS_IN_CACHE_FLUSH,
        unique_ttl,
        &ipv4.octets(),
    );

    pkt
}

/// Decodes a DNS QNAME (supporting RFC 1035 `0xC0` pointer compression with cycle protection)
/// into a lowercase dot-separated string, returning `(name, next_offset)`.
fn decode_qname(packet: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels = Vec::with_capacity(6);
    let mut pos = start;
    let mut next_after_name = None;
    let mut jumps = 0usize;

    loop {
        let len_byte = *packet.get(pos)?;
        if len_byte == 0 {
            if next_after_name.is_none() {
                next_after_name = Some(pos + 1);
            }
            break;
        }
        match len_byte & 0xC0 {
            0xC0 => {
                // Compression pointer: 14-bit offset into `packet`
                let b2 = *packet.get(pos + 1)?;
                let target = (((len_byte & 0x3F) as usize) << 8) | (b2 as usize);
                if target >= packet.len() || jumps >= 8 {
                    return None;
                }
                if next_after_name.is_none() {
                    next_after_name = Some(pos + 2);
                }
                pos = target;
                jumps += 1;
            }
            0x00 => {
                let len = len_byte as usize;
                let end = pos + 1 + len;
                let slice = packet.get(pos + 1..end)?;
                labels.push(String::from_utf8_lossy(slice).to_ascii_lowercase());
                pos = end;
            }
            _ => return None, // Reserved label type
        }
        if labels.len() > 32 {
            return None;
        }
    }

    Some((labels.join("."), next_after_name.unwrap_or(pos)))
}

/// Inspects an incoming UDP mDNS packet and decides whether it queries our AirPlay/RAOP service
/// or host, distinguishing RFC 6762 `QU` (unicast response requested) from `QM` (multicast) and
/// legacy unicast queries (`src_port != 5353`).
pub fn classify_query(packet: &[u8], host_label: &str, src_port: u16) -> QueryReply {
    if packet.len() < 12 {
        return QueryReply::default();
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    // Ignore responses (QR == 1) and packets with no questions.
    if (flags & 0x8000) != 0 || qdcount == 0 {
        return QueryReply::default();
    }

    let host_fqdn = format!("{}.local", host_label.to_ascii_lowercase());
    let mut offset = 12usize;
    let mut reply = QueryReply::default();

    for _ in 0..qdcount.min(32) {
        let Some((qname, next)) = decode_qname(packet, offset) else {
            break;
        };
        if next + 4 > packet.len() {
            break;
        }
        let _qtype = u16::from_be_bytes([packet[next], packet[next + 1]]);
        let qclass = u16::from_be_bytes([packet[next + 2], packet[next + 3]]);
        offset = next + 4;

        let matches = qname == "_airplay._tcp.local"
            || qname == "_raop._tcp.local"
            || qname == "_services._dns-sd._udp.local"
            || qname == host_fqdn
            || qname.ends_with("._airplay._tcp.local")
            || qname.ends_with("._raop._tcp.local");
        if matches {
            if src_port != MDNS_PORT || (qclass & QCLASS_UNICAST_RESPONSE) != 0 {
                reply.unicast = true;
            } else {
                reply.multicast = true;
            }
        }
    }

    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_spec() -> MdnsServiceSpec {
        MdnsServiceSpec {
            service_name: "ProMirror[TEST]".into(),
            raop_instance: "280C50722FEF@ProMirror[TEST]".into(),
            host_label: "promirror-280c50722fef".into(),
            airplay_port: 46666,
            raop_port: 46666,
            airplay_txt: encode_txt_records(&["deviceid=28:0C:50:72:2F:EF", "vv=2"]),
            raop_txt: encode_txt_records(&["ch=2", "sr=44100", "vv=2"]),
        }
    }

    fn build_query(questions: &[(&[&str], u16, u16)]) -> Vec<u8> {
        let mut pkt = Vec::new();
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes()); // QR=0 (query)
        pkt.extend_from_slice(&(questions.len() as u16).to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        for (labels, qtype, qclass) in questions {
            dns_encode_name(labels, &mut pkt);
            pkt.extend_from_slice(&qtype.to_be_bytes());
            pkt.extend_from_slice(&qclass.to_be_bytes());
        }
        pkt
    }

    #[test]
    fn builds_valid_9_record_announcement_and_goodbye() {
        let spec = sample_spec();
        let pkt = build_announcement(&spec, Ipv4Addr::new(192, 168, 1, 50), false);
        assert_eq!(u16::from_be_bytes([pkt[2], pkt[3]]), 0x8400);
        assert_eq!(u16::from_be_bytes([pkt[6], pkt[7]]), 9);
        assert!(pkt.ends_with(&[192, 168, 1, 50]));

        // Goodbye packet must set TTL = 0 on the final A record too.
        let bye = build_announcement(&spec, Ipv4Addr::new(192, 168, 1, 50), true);
        let ttl_pos = bye.len() - 4 - 2 - 4;
        assert_eq!(u32::from_be_bytes([bye[ttl_pos], bye[ttl_pos + 1], bye[ttl_pos + 2], bye[ttl_pos + 3]]), 0);
    }

    #[test]
    fn classifies_ios_qu_unicast_qm_multicast_and_compressed_queries() {
        let host = "promirror-280c50722fef";

        // iOS Control Center QU query (QCLASS = 0x8001)
        let qu = build_query(&[(&["_airplay", "_tcp", "local"], 12, 0x8001)]);
        assert_eq!(
            classify_query(&qu, host, 5353),
            QueryReply { multicast: false, unicast: true }
        );

        // Standard multicast QM query (QCLASS = 0x0001)
        let qm = build_query(&[(&["_raop", "_tcp", "local"], 12, 0x0001)]);
        assert_eq!(
            classify_query(&qm, host, 5353),
            QueryReply { multicast: true, unicast: false }
        );

        // Legacy unicast query from non-5353 source port
        assert_eq!(
            classify_query(&qm, host, 54321),
            QueryReply { multicast: false, unicast: true }
        );

        // Pointer-compressed second question: Q1=_airplay._tcp.local, Q2=_raop + ptr to ._tcp.local
        let mut comp = build_query(&[(&["_airplay", "_tcp", "local"], 12, 0x0001)]);
        // Set QDCOUNT = 2
        comp[5] = 2;
        // Offset 12 has len(8) "_airplay", offset 21 has len(4) "_tcp", "local", 0
        comp.push(5);
        comp.extend_from_slice(b"_raop");
        comp.extend_from_slice(&[0xC0, 21]); // pointer to `_tcp.local`
        comp.extend_from_slice(&12u16.to_be_bytes());
        comp.extend_from_slice(&0x8001u16.to_be_bytes()); // QU
        assert_eq!(
            classify_query(&comp, host, 5353),
            QueryReply { multicast: true, unicast: true }
        );

        // Unrelated service query -> ignored
        let other = build_query(&[(&["_ipp", "_tcp", "local"], 12, 0x0001)]);
        assert!(!classify_query(&other, host, 5353).should_reply());

        // Response packet (QR=1) -> ignored
        let resp = build_announcement(&sample_spec(), Ipv4Addr::new(192, 168, 1, 50), false);
        assert!(!classify_query(&resp, host, 5353).should_reply());
    }
}
