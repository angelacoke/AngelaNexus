import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { importConfig, inspectImport } from "../src/core/import-pipeline.js";

// Local-conversion 18-format fixtures (see docs/import-pipeline.md).
// The JS control layer runs recognition smoke only: formats the current
// pipeline cannot parse yet are pinned as "unrecognized" in the manifest
// backlog for the Rust config crate, not treated as failures. A format
// that regresses from recognized, or starts parsing without a manifest
// baseline update, fails here.

const dir = join(dirname(fileURLToPath(import.meta.url)), "fixtures", "import-formats");
const manifest = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"));

test("manifest covers exactly the 18 local-conversion formats, one file each", () => {
  assert.equal(manifest.formats.length, 18);
  const files = readdirSync(dir).filter((name) => /^\d\d-/.test(name)).sort();
  assert.deepEqual(files, manifest.formats.map((entry) => entry.file).sort());
  assert.equal(new Set(manifest.formats.map((entry) => entry.id)).size, 18);
});

test("fixtures carry only generic identifiers (no real subscription material)", () => {
  for (const entry of manifest.formats) {
    const text = readFileSync(join(dir, entry.file), "utf8");
    // Every host-like token must be example.com / example / loopback / RFC1918-ish fixture space.
    for (const match of text.matchAll(/[a-z0-9-]+(?:\.[a-z0-9-]+)+(?::\d+)?/gi)) {
      const host = match[0].replace(/:\d+$/, "").toLowerCase();
      assert.ok(
        host === "example.com" || host.endsWith(".example.com") ||
          ["1.1.1.1", "127.0.0.1", "0.0.0.0"].includes(host) || host.startsWith("10."),
        `${entry.file}: non-generic host ${host}`,
      );
    }
    for (const match of text.matchAll(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi)) {
      assert.match(match[0], /^00000000-0000-4000-8000-00000000000\d$/, `${entry.file}: non-generic UUID`);
    }
    assert.doesNotMatch(text, /token=|api[_-]?key|subscribe|subscription/i, `${entry.file}: credential-like marker`);
    // base64-wrapped fixtures must decode to generic material too.
    if (entry.id === "base64") {
      const decoded = Buffer.from(text.trim(), "base64").toString("utf8");
      assert.match(decoded, /example\.com/);
      assert.doesNotMatch(decoded, /(?<!\.example)\.(?:com|net|org|io|cc|me|top|xyz)\b(?!$)/m);
    }
  }
});

for (const entry of manifest.formats) {
  test(`import smoke: ${entry.id} (${entry.jsSmokeBaseline})`, () => {
    const text = readFileSync(join(dir, entry.file), "utf8");
    if (entry.jsSmokeBaseline === "recognized") {
      const result = importConfig(text);
      assert.equal(result.model.nodeCount, entry.expectedNodes, `${entry.id}: node count`);
      for (const node of result.model.nodes) {
        assert.ok(node.name, `${entry.id}: node name present`);
        assert.ok(node.endpoint?.server || node.server, `${entry.id}: node server present`);
      }
    } else if (entry.jsSmokeBaseline === "detected-no-nodes") {
      const detection = inspectImport(text).detection;
      assert.notEqual(detection.kind, "unknown", `${entry.id}: format must stay detected`);
      assert.equal(importConfig(text).model.nodeCount, 0, `${entry.id}: baseline is zero nodes; update manifest when extraction lands`);
    } else {
      assert.equal(entry.jsSmokeBaseline, "unrecognized");
      assert.throws(() => importConfig(text), /unsupported subscription format/, `${entry.id}: baseline is unrecognized; update manifest when the parser lands`);
    }
  });
}
