#!/usr/bin/env python3
"""Generate correctness2 corpus: rule types added after the desktop A/B
(DOMAIN-WILDCARD, PROCESS-*-WILDCARD, IP-SUFFIX, IP-ASN, IN-PORT,
DSCP, UID, IN-TYPE, IN-USER, IN-NAME, REMATCH-NAME, SUB-RULE,
RULE-SET domain/ipcidr/classical) plus logic combinations.

Golden output is produced by the mihomo Go harness:
  harness golden <data-dir> correctness2.json correctness2-golden.json
data-dir must contain GeoSite.dat/GeoIP.dat/ASN.mmdb (see
angelaclash-core docs/evidence/data-hashes.txt (see README.md) for the pinned data versions).
"""
import json
import pathlib

RULES = [
    "DOMAIN-WILDCARD,*.wild.example.com,WILD1",
    "DOMAIN-WILDCARD,cdn-?.example.net,WILD2",
    "PROCESS-NAME-WILDCARD,chrome*,PWILD1",
    "PROCESS-PATH-WILDCARD,/usr/bin/*,PWILD2",
    "IP-SUFFIX,0.0.0.1/8,IPSUF1",
    "IP-SUFFIX,0.0.31.9/16,IPSUF2",
    "SRC-IP-SUFFIX,0.0.0.5/8,IPSUF-SRC5",
    "IP-SUFFIX,::1/128,IPSUF6",
    "IP-ASN,15169,ASN-GOOGLE",
    "SRC-IP-ASN,13335,ASN-SRC-CF",
    "IN-PORT,7890-7892,INPORT",
    "DSCP,46,DSCP-EF",
    "DSCP,8-15/24,DSCP-RANGE",
    "UID,10000-19999,UID-APP",
    "IN-TYPE,SOCKS,INTYPE-SOCKS",
    "IN-TYPE,TUN/REDIR,INTYPE-TUN",
    "IN-USER,alice/bob,INUSER",
    "IN-NAME,listener-a,INNAME",
    "REMATCH-NAME,rematch-x,REMATCH",
    "AND,((DOMAIN-SUFFIX,logic.example.com),(IN-TYPE,HTTP)),LOGIC-AND",
    "OR,((DSCP,63),(UID,0)),LOGIC-OR",
    "NOT,((IN-USER,carol)),LOGIC-NOT",
    "SUB-RULE,(DOMAIN-SUFFIX,sub.example.com),sub1",
    "SUB-RULE,(AND,((NETWORK,UDP),(DST-PORT,53))),sub2",
    "RULE-SET,prov-domain,SET-DOMAIN",
    "RULE-SET,prov-ip,SET-IP",
    "RULE-SET,prov-ip,SET-IP-SRC,src",
    "RULE-SET,prov-classical,SET-CLASSICAL",
    "DOMAIN-REGEX,^api\\d+\\.example\\.org$,REGEX1",
    "SRC-IP-SUFFIX,0.0.0.0/0,IPSUF-SRC0",
    "DOMAIN-WILDCARD,*,WILD-ALL",
    "MATCH,FINAL",
]

SUB_RULES = {
    "sub1": [
        "DOMAIN,exact.sub.example.com,PASS-RULE",
        "DOMAIN-SUFFIX,sub.example.com,SUB1-HIT",
        "MATCH,SUB1-FINAL",
    ],
    "sub2": [
        "IP-CIDR,1.2.3.0/24,SUB2-DNS",
        "SUB-RULE,(DST-PORT,53),sub1",
        "MATCH,SUB2-FINAL",
    ],
}

PROVIDERS = {
    "prov-domain": {
        "behavior": "domain",
        "payload": [
            "+.prov.example.com",
            "exact.prov.net",
            "*.star.prov.net",
            ".subonly.prov.net",
            "bad/line.example.com",
            "trailing.example.com.",
        ],
    },
    "prov-ip": {
        "behavior": "ipcidr",
        "payload": ["203.0.113.0/24", "2001:db8::/32", "not-a-cidr", "198.51.100.7"],
    },
    "prov-classical": {
        "behavior": "classical",
        "payload": [
            "DOMAIN-SUFFIX,classical.example.com",
            "IP-CIDR,192.0.2.0/24,no-resolve",
            "DST-PORT,8443",
            "MATCH,SHOULD-SKIP",
            "RULE-SET,prov-domain,SHOULD-SKIP",
            "BOGUS-TYPE,whatever",
            "DOMAIN-WILDCARD,*.classical-wild.example.com",
        ],
    },
}


def q(**kw):
    base = {
        "host": "",
        "dstIP": "",
        "srcIP": "",
        "dstPort": 443,
        "srcPort": 50000,
        "inPort": 0,
        "process": "",
        "processPath": "",
        "network": "tcp",
        "inType": "HTTP",
        "inName": "",
        "inUser": "carol",
        "rematchName": "",
        "dscp": 0,
        "uid": 0,
    }
    base.update(kw)
    return base


QUERIES = [
    q(host="a.wild.example.com"),
    q(host="wild.example.com"),
    q(host="a.b.wild.example.com"),
    q(host="cdn-1.example.net"),
    q(host="cdn-12.example.net"),
    q(host="CDN-X.EXAMPLE.NET"),
    q(process="Chrome"),
    q(process="chromium"),
    q(process="firefox", processPath="/usr/bin/firefox"),
    q(processPath="/opt/bin/firefox"),
    q(dstIP="10.20.30.1"),
    q(dstIP="10.20.30.2"),
    q(dstIP="10.20.31.9"),
    q(dstIP="2001:db8::1", srcIP="192.168.1.5"),
    q(dstIP="::1"),
    q(dstIP="::ffff:10.20.30.1"),
    q(dstIP="8.8.8.8"),
    q(dstIP="8.8.4.4"),
    q(dstIP="1.1.1.1", srcIP="1.0.0.1"),
    q(srcIP="1.1.1.1", dstIP="9.9.9.9"),
    q(inPort=7890),
    q(inPort=7892),
    q(inPort=7893),
    q(dscp=46),
    q(dscp=10),
    q(dscp=24),
    q(dscp=16),
    q(uid=10000),
    q(uid=19999),
    q(uid=20000),
    q(uid=0),
    q(inType="SOCKS4"),
    q(inType="SOCKS5"),
    q(inType="TUN"),
    q(inType="REDIR"),
    q(inType="HTTPS"),
    q(inUser="alice"),
    q(inUser="Alice"),
    q(inUser="bob"),
    q(inName="listener-a"),
    q(inName="Listener-A"),
    q(rematchName="rematch-x"),
    q(inUser="dave"),
    q(host="www.logic.example.com", inType="HTTP"),
    q(host="www.logic.example.com", inType="TUN"),
    q(dscp=63),
    q(host="exact.sub.example.com"),
    q(host="other.sub.example.com"),
    q(host="sub.example.com"),
    q(network="udp", dstPort=53, dstIP="1.2.3.4"),
    q(network="udp", dstPort=53, dstIP="5.6.7.8", host="exact.sub.example.com"),
    q(network="udp", dstPort=53, dstIP="9.9.9.9"),
    q(network="tcp", dstPort=53, dstIP="8.8.8.8"),
    q(host="prov.example.com"),
    q(host="a.prov.example.com"),
    q(host="exact.prov.net"),
    q(host="x.star.prov.net"),
    q(host="star.prov.net"),
    q(host="a.b.star.prov.net"),
    q(host="subonly.prov.net"),
    q(host="a.subonly.prov.net"),
    q(dstIP="203.0.113.9"),
    q(dstIP="2001:db8::99"),
    q(dstIP="198.51.100.7"),
    q(srcIP="203.0.113.9", dstIP="10.0.0.2"),
    q(host="www.classical.example.com"),
    q(dstIP="192.0.2.55"),
    q(dstPort=8443),
    q(host="a.classical-wild.example.com"),
    q(host="api7.example.org"),
    q(host="api.example.org"),
    q(host=""),
    q(host="unmatched.example.xyz"),
    q(srcIP="10.1.2.3", dstIP="10.4.5.6"),
]

if __name__ == "__main__":
    corpus = {
        "rules": RULES,
        "queries": QUERIES,
        "subRules": SUB_RULES,
        "providers": PROVIDERS,
    }
    out = pathlib.Path(__file__).with_name("correctness2.json")
    out.write_text(json.dumps(corpus, indent=1, ensure_ascii=False) + "\n")
    print(f"wrote {out}: {len(RULES)} rules, {len(QUERIES)} queries")
