#!/usr/bin/env python3
"""Generate correctness + bench corpora for mihomo rule-matching differential test.
Deterministic (fixed seed). Rule target = T<index> so golden output identifies hit rule.
"""
import json, random, ipaddress, re

rng = random.Random(20261216)

def q(host="", dst="", src="100.64.0.10", dport=443, sport=51000, process="", ppath="", network="tcp"):
    return {"host": host, "dstIP": dst, "srcIP": src, "dstPort": dport,
            "srcPort": sport, "process": process, "processPath": ppath, "network": network}

# ---------------- correctness corpus ----------------
rules = []
def R(s): rules.append(s)

# DOMAIN exact (incl case in payload, trailing dot payload)
R("DOMAIN,Exact.Example.COM,T")
R("DOMAIN,trailing.example.com.,T")
R("DOMAIN,localhost,T")
# DOMAIN-SUFFIX
R("AND,((DOMAIN-SUFFIX,corp.example.com),(DST-PORT,443)),T")
R("DOMAIN-SUFFIX,example.com,T")
R("DOMAIN-SUFFIX,sub.deep.example.org,T")
R("DOMAIN-SUFFIX,EXAMPLE.NET,T")
# DOMAIN-KEYWORD
R("DOMAIN-KEYWORD,tracker,T")
R("DOMAIN-KEYWORD,Ads,T")
# DOMAIN-REGEX (regexp2, ignore-case, unanchored)
R(r"DOMAIN-REGEX,^cdn[0-9]+\.example\.io$,T")
R(r"DOMAIN-REGEX,(^|\.)video-[a-z]+\.net,T")
R(r"DOMAIN-REGEX,^.*\.googlevideo\.com$,T")
# IP-CIDR v4/v6 + no-resolve param + src param
R("IP-CIDR,10.0.0.0/8,T,no-resolve")
R("IP-CIDR,203.0.113.0/24,T")
R("IP-CIDR6,2001:db8::/32,T,no-resolve")
R("IP-CIDR,198.51.100.7/32,T,no-resolve")
R("IP-CIDR,192.168.0.0/16,T,src")
R("IP-CIDR,0.0.0.0/0,T,no-resolve")  # would catch all v4 dst; put after specific, before geoip? keep later instead
rules.pop()  # move to near end
# GEOIP / GEOSITE (real data)
R("GEOSITE,cn,T")
R("GEOIP,CN,T,no-resolve")
R("GEOIP,lan,T,no-resolve")
R("GEOSITE,category-ads-all,T")
R("GEOIP,US,T,no-resolve")
# PROCESS-NAME (EqualFold)
R("PROCESS-NAME,chrome.exe,T")
R("PROCESS-NAME,Telegram,T")
# ports: single, range, list
R("DST-PORT,853,T")
R("DST-PORT,8000-9000,T")
R("SRC-PORT,40000-41000,T")
R("DST-PORT,80/8080,T")
# logic

R("OR,((DOMAIN-KEYWORD,streaming),(PROCESS-NAME,mpv.exe)),T")
R("AND,((NOT,((DOMAIN-SUFFIX,example.com))),(DST-PORT,10443)),T")
R("AND,((OR,((DOMAIN,a.other.org),(DOMAIN,b.other.org))),(NETWORK,udp)),T")
R("NOT,((DST-PORT,1)),T")
R("IP-CIDR,0.0.0.0/0,T,no-resolve")
R("MATCH,T")
# assign unique targets
rules = [re.sub(r",T(?=,|$)", f",T{i:03d}", r) for i, r in enumerate(rules)]

queries = []
hosts = [
    "exact.example.com", "EXACT.EXAMPLE.COM", "www.exact.example.com", "exact.example.com.",
    "trailing.example.com", "trailing.example.com.", "localhost", "LOCALHOST",
    "example.com", "www.example.com", "a.b.c.example.com", "notexample.com",
    "example.com.evil.com", "sub.deep.example.org", "x.sub.deep.example.org",
    "deep.example.org", "example.net", "WWW.EXAMPLE.NET", "badexample.net",
    "tracker.foo.com", "mytrackerbar.net", "ads.example.org", "ADS.foo",
    "cdn1.example.io", "cdn123.example.io", "cdn.example.io", "xcdn1.example.io",
    "video-abc.net", "www.video-xyz.net", "video-.net",
    "rr1.googlevideo.com", "googlevideo.com",
    "www.baidu.com", "baidu.com", "www.qq.com", "taobao.com", "www.taobao.com",
    "doubleclick.net", "www.doubleclick.net", "googleads.g.doubleclick.net",
    "corp.example.com", "app.corp.example.com", "streaming.foo.tv", "a.example.com",
    "b.example.com", "random-host-xyz.org", "", "com", ".example.com", "example.com..",
]
for h in hosts:
    queries.append(q(host=h))
    queries.append(q(host=h, dport=80))
    queries.append(q(host=h, process="chrome.exe"))
    queries.append(q(host=h, process="CHROME.EXE", dport=853))
ips = [
    "10.0.0.1", "10.255.255.255", "11.0.0.1", "203.0.113.0", "203.0.113.255",
    "203.0.114.1", "198.51.100.7", "198.51.100.8", "8.8.8.8", "1.1.1.1",
    "114.114.114.114", "223.5.5.5", "180.76.76.76", "192.168.1.1", "172.16.0.5",
    "127.0.0.1", "224.0.0.1", "169.254.1.1", "0.0.0.0", "255.255.255.255",
    "2001:db8::1", "2001:db8:ffff::ffff", "2001:db9::1", "2606:4700:4700::1111",
    "2400:3200::1", "::1", "fe80::1", "::ffff:10.0.0.1", "::ffff:8.8.8.8",
]
for ip in ips:
    queries.append(q(dst=ip))
    queries.append(q(host="unknown-host-xyz.org", dst=ip))
    queries.append(q(dst=ip, src="192.168.5.5"))
    queries.append(q(dst=ip, src="10.1.2.3"))
for p in [79, 80, 443, 853, 8080, 7999, 8000, 8500, 9000, 9001]:
    queries.append(q(host="port-test-xyz.org", dport=p))
for p in [39999, 40000, 40500, 41000, 41001]:
    queries.append(q(host="sport-test-xyz.org", sport=p))
for proc in ["chrome.exe", "Chrome.EXE", "telegram", "Telegram", "mpv.exe", "firefox.exe", ""]:
    queries.append(q(host="proc-test-xyz.org", process=proc))
queries.append(q(host="a.other.org", network="udp"))
queries.append(q(host="a.other.org", network="tcp"))
queries.append(q(host="b.other.org", network="udp", dport=53))
queries.append(q(host="unknown-xyz.org", dst="2001:db9::5", dport=1))
queries.append(q(host="unknown-xyz.org", dst="240.0.0.1", dport=1))
queries.append(q(host="unknown-xyz.org", dport=10443))
queries.append(q(host="www.example.com", dport=10443))
queries.append(q(host="zzz.example.com", dport=1))
# random fuzz queries
words = ["www", "api", "cdn", "ads", "tracker", "video", "mail", "static", "img", "x", "deep", "sub"]
tlds = ["com", "net", "org", "io", "cn", "tv"]
for _ in range(1500):
    n = rng.randint(1, 4)
    host = ".".join(rng.choice(words) for _ in range(n)) + "." + rng.choice(tlds)
    if rng.random() < 0.2: host = host.upper()
    dst = str(ipaddress.IPv4Address(rng.getrandbits(32))) if rng.random() < 0.7 else ""
    queries.append(q(host=host, dst=dst, dport=rng.choice([80, 443, 853, 8080, 53, 12345]),
                     process=rng.choice(["", "chrome.exe", "mpv.exe", "other.exe"])))
for _ in range(500):
    dst = str(ipaddress.IPv6Address(rng.getrandbits(128)))
    queries.append(q(dst=dst, host=rng.choice(["", "v6-test-xyz.org"])))

json.dump({"rules": rules, "queries": queries}, open("correctness.json", "w"))
print("correctness rules", len(rules), "queries", len(queries))

# ---------------- bench corpus ----------------
brules = []
# realistic order: process/port/logic early, big suffix block, geosite/geoip, cidr block, match
brules.append("PROCESS-NAME,chrome.exe,T")
brules.append("DST-PORT,853,T")
brules.append("DOMAIN-KEYWORD,tracker,T")
for i in range(30000):
    brules.append(f"DOMAIN-SUFFIX,host{i}.cdn{i % 500}.example{i % 97}.com,T")
for i in range(2000):
    brules.append(f"DOMAIN,exact{i}.example.com,T")
for i in range(300):
    brules.append(f"DOMAIN-KEYWORD,kw{i}ads,T")
for i in range(100):
    brules.append(rf"DOMAIN-REGEX,^node{i}-[a-z]+\.example\.net$,T")
brules.append("GEOSITE,cn,T")
brules.append("GEOSITE,category-ads-all,T")
brules.append("GEOIP,CN,T,no-resolve")
for i in range(5000):
    brules.append(f"IP-CIDR,{i % 223 + 1}.{(i // 223) % 256}.0.0/16,T,no-resolve")
for i in range(1000):
    brules.append(f"IP-CIDR6,2001:{i:x}::/48,T,no-resolve")
brules.append("MATCH,T")
brules = [re.sub(r",T(?=,|$)", f",T{i:05d}", r) for i, r in enumerate(brules)]

bqueries = []
for i in range(20000):
    kind = i % 10
    if kind < 3:  # suffix hit at varying depth
        j = rng.randrange(30000)
        bqueries.append(q(host=f"www.host{j}.cdn{j % 500}.example{j % 97}.com"))
    elif kind == 3:  # geosite cn hit
        bqueries.append(q(host=rng.choice(["www.baidu.com", "www.qq.com", "taobao.com", "www.jd.com", "bilibili.com"])))
    elif kind == 4:  # geoip / cidr
        bqueries.append(q(dst=str(ipaddress.IPv4Address(rng.getrandbits(32)))))
    elif kind == 5:  # keyword/regex zone miss -> falls deep
        bqueries.append(q(host=f"node{rng.randrange(100)}-abc.example.net"))
    elif kind == 6:  # exact hit
        bqueries.append(q(host=f"exact{rng.randrange(2000)}.example.com"))
    elif kind == 7:  # full miss -> MATCH
        bqueries.append(q(host=f"miss{rng.randrange(10**6)}.nowhere-{rng.randrange(10**6)}.org",
                          dst="240.0.0.1"))
    elif kind == 8:  # early hit
        bqueries.append(q(host="anything.example.org", process="chrome.exe"))
    else:  # v6
        bqueries.append(q(dst=str(ipaddress.IPv6Address(rng.getrandbits(128)))))
json.dump({"rules": brules, "queries": bqueries}, open("bench.json", "w"))
print("bench rules", len(brules), "queries", len(bqueries))
