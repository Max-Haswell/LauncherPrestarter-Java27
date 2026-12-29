import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";

const source = stripTypeScriptTypes(
    readFileSync(new URL("../src/lib/download-speed.ts", import.meta.url), "utf8"),
);
const module = await import(`data:text/javascript;base64,${Buffer.from(source).toString("base64")}`);
const { updateDownloadSpeed } = module;

// A resumed archive starts at a nonzero counter; those old bytes are not new download speed.
let update = updateDownloadSpeed(null, 0, 50_000_000, 1_000);
assert.equal(update.speed, 0);
assert.deepEqual(update.sample, { time: 1_000, bytes: 50_000_000 });
update = updateDownloadSpeed(update.sample, update.speed, 60_000_000, 2_000);
assert.equal(update.speed, 10);

// Events inside the averaging window keep the last stable value and its baseline.
const stable = updateDownloadSpeed(update.sample, update.speed, 61_000_000, 2_200);
assert.equal(stable.speed, 10);
assert.deepEqual(stable.sample, { time: 2_000, bytes: 60_000_000 });

// A fresh/restarted counter must not produce a negative speed or use the old baseline.
update = updateDownloadSpeed(stable.sample, stable.speed, 1_000, 3_000);
assert.equal(update.speed, 0);
assert.deepEqual(update.sample, { time: 3_000, bytes: 1_000 });
update = updateDownloadSpeed(update.sample, update.speed, 1_000, 4_000);
assert.equal(update.speed, 0);

console.log("Download speed samples are correct");
