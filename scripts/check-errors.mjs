// Checks src/lib/errors.check.ts with the TypeScript compiler: Node 22 of the CI cannot run it directly.
import { readFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { fileURLToPath } from "node:url";

const url = (path) => new URL(path, import.meta.url);
const asModule = async (path) => {
    const file = url(path);
    const js = stripTypeScriptTypes(readFileSync(file, "utf8"));
    return `data:text/javascript;base64,${Buffer.from(js).toString("base64")}`;
};

const check = stripTypeScriptTypes(readFileSync(url("../src/lib/errors.check.ts"), "utf8"))
    .replace('"./i18n"', JSON.stringify(await asModule("../src/lib/i18n.ts")));
await import(`data:text/javascript;base64,${Buffer.from(check).toString("base64")}`);
console.log("Error explanations are correct");
