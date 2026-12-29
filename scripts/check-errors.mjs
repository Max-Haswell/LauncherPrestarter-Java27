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

// Browser language tags are case-insensitive; the initial choice must normalize them too.
const { initialLanguage } = await import(await asModule("../src/lib/i18n.ts"));
const navigatorDescriptor = Object.getOwnPropertyDescriptor(globalThis, "navigator");
const storageDescriptor = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
Object.defineProperty(globalThis, "navigator", { configurable: true, value: { language: "RU-ru" } });
Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    value: { getItem: () => null, setItem: () => {} },
});
try {
    if (initialLanguage() !== "ru") throw new Error("Wrong initial language for an uppercase locale");
} finally {
    if (navigatorDescriptor) Object.defineProperty(globalThis, "navigator", navigatorDescriptor);
    else Reflect.deleteProperty(globalThis, "navigator");
    if (storageDescriptor) Object.defineProperty(globalThis, "localStorage", storageDescriptor);
    else Reflect.deleteProperty(globalThis, "localStorage");
}

console.log("Error explanations are correct");
