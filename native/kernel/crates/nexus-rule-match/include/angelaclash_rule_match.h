/* AngelaClash Core — rule matching module, C ABI.
 *
 * Load a mihomo-compatible rule set once, then classify connections.
 * First hit wins, exactly like the mihomo rule engine.
 *
 * Fallback contract: if acrm_load returns NULL because a construct is
 * unsupported (error message starts with "unsupported:"), the host
 * must fall back to its Go engine for the whole rule set. The module
 * never silently approximates a rule it cannot evaluate exactly.
 *
 * Handles are immutable after load and safe to query concurrently.
 * Do not free a handle while queries are in flight.
 */
#ifndef ANGELACLASH_RULE_MATCH_H
#define ANGELACLASH_RULE_MATCH_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct acrm_rule_set acrm_rule_set;

/* config_json shape:
 * {
 *   "rules": ["DOMAIN,example.com,DIRECT", "MATCH,PROXY"],
 *   "dataDir": "/path/with/GeoSite.dat,GeoIP.dat,ASN.mmdb",
 *   "subRules": { "set-name": ["DOMAIN,a.com,X", "MATCH,Y"] },
 *   "providers": {
 *     "prov-name": { "behavior": "domain|ipcidr|classical",
 *                    "payload": ["+.example.com"] }
 *   }
 * }
 * Returns NULL on error; see acrm_last_error().
 */
acrm_rule_set *acrm_load(const char *config_json);

/* query_json shape (all fields optional):
 * {
 *   "host": "www.example.com", "dstIp": "1.2.3.4", "srcIp": "10.0.0.2",
 *   "dstPort": 443, "srcPort": 50000, "inPort": 7890,
 *   "process": "chrome", "processPath": "/usr/bin/chrome",
 *   "inType": "TUN", "inName": "listener", "inUser": "alice",
 *   "rematchName": "", "dscp": 0, "uid": 10001, "udp": false
 * }
 * Returns the first-hit rule index, -1 for no match, -2 on bad input.
 * On a hit, the matched target (for SUB-RULE: the inner adapter) is
 * written to target_buf, NUL-terminated and truncated to fit.
 * target_buf may be NULL when target_cap is 0.
 */
int acrm_match(const acrm_rule_set *set, const char *query_json,
               char *target_buf, size_t target_cap);

/* Field-wise query (no JSON per query). String fields may be NULL.
 * in_type uses the mihomo Type order: 0=HTTP 1=HTTPS 2=SOCKS4
 * 3=SOCKS5 4=SHADOWSOCKS 5=SNELL 6=VMESS 7=VLESS 8=REDIR 9=TPROXY
 * 10=TROJAN 11=TUNNEL 12=TUN 13=TUIC 14=HYSTERIA2 15=ANYTLS
 * 16=MIERU 17=SUDOKU 18=TRUSTTUNNEL 19=SHADOWQUIC 20=INNER. */
typedef struct {
    const char *host;
    const char *process;
    const char *process_path;
    const char *in_name;
    const char *in_user;
    const char *rematch_name;
    const char *dst_ip;
    const char *src_ip;
    uint16_t dst_port;
    uint16_t src_port;
    uint16_t in_port;
    uint8_t dscp;
    uint8_t udp;
    uint8_t in_type;
    uint32_t uid;
} acrm_query;

int acrm_match_fields(const acrm_rule_set *set, const acrm_query *query,
                      char *target_buf, size_t target_cap);

size_t acrm_rule_count(const acrm_rule_set *set);

/* Free a handle from acrm_load. NULL is a no-op. */
void acrm_free(acrm_rule_set *set);

/* Last error message for this thread (never NULL, may be empty).
 * Valid until the next acrm_* call on this thread. */
const char *acrm_last_error(void);

const char *acrm_version(void);

#ifdef __cplusplus
}
#endif

#endif /* ANGELACLASH_RULE_MATCH_H */
