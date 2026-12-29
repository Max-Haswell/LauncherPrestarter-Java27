// Run by `yarn check:types` in CI: a message from the prestarter must get the right explanation and buttons.
import { canReinstall, canStartOver, canUseInstalled, errorKind, fromSharedLanguage, localize, texts } from "./i18n";

if (
    fromSharedLanguage("ru-RU") !== "ru" ||
    fromSharedLanguage("uk_UA") !== "ru" ||
    fromSharedLanguage("BE") !== "ru" ||
    fromSharedLanguage("en-GB") !== "en" ||
    fromSharedLanguage("") !== undefined ||
    fromSharedLanguage(null) !== undefined
) {
    throw new Error("Wrong shared language normalization");
}

const report = (message: string, kind: string, explanation: RegExp, reinstall: boolean) => {
    if (
        errorKind(message) !== kind ||
        !explanation.test(texts.ru.explain(message)) ||
        !explanation.test(texts.en.explain(message)) ||
        canReinstall(message) !== reinstall
    ) {
        throw new Error(`Wrong explanation for: ${message}`);
    }
};

report("Request failed: https://x (404 Not Found)", "missing", /404/, false);
report("Cannot replace the old Java. Close the launcher and the game, then retry", "busy", /занята|in use/, false);
report("Cannot move Java into place. Close the launcher and the game, then retry", "busy", /занята|in use/, false);
report("Cannot unpack C:\\Games\\Haswell.Test\\a.dll: Access is denied. (os error 5)", "locked", /Переустановить|Reinstall/, true);
report("Cannot start C:\\x\\javaw.exe", "locked", /Переустановить|Reinstall/, true);
report("Cannot start the launcher: Cannot start C:\\x\\javaw.exe", "nostart", /не запустился|did not start/, true);
if (
    !canUseInstalled("Cannot start the launcher") ||
    !canUseInstalled("Cannot use the folder C:\\Games\\Haswell.Test: Access is denied. (os error 5)") ||
    !canUseInstalled("Something else") ||
    canUseInstalled("No launcher inside this file.") ||
    canUseInstalled("Not enough disk space: 500 MB needed, 10 MB free")
) {
    throw new Error("Wrong decision about the installed Java");
}
report("Cannot use the folder C:\\Games\\Haswell.Test: Access is denied. (os error 5)", "access", /другую доступную папку|another available folder/, false);
// A player is never asked to delete anything by hand.
for (const message of [
    "Cannot unpack C:\\Games\\Haswell.Test\\a.dll: Access is denied. (os error 5)",
    "Cannot use the folder C:\\Games\\Haswell.Test: Access is denied. (os error 5)",
    "Cannot start the launcher: Cannot start C:\\x\\javaw.exe",
    "Cannot replace the old Java. Close the launcher and the game, then retry",
    "Something else",
]) {
    if (/удалит|удалите|удали\b|delete|remove (the )?(folder|file)/i.test(texts.ru.explain(message) + " / " + texts.en.explain(message))) {
        throw new Error(`Asks the player to delete something: ${message}`);
    }
}
for (const message of [
    "Cannot replace the old Java. Close the launcher and the game, then retry",
    "Cannot start the launcher: Cannot start C:\\x\\javaw.exe",
    "Cannot use the folder C:\\Games\\Haswell.Test: Access is denied. (os error 5)",
    "Something else",
]) {
    if (!/Повторить/.test(texts.ru.explain(message)) || !/Retry/.test(texts.en.explain(message))) {
        throw new Error(`Does not tell the player to try again: ${message}`);
    }
}
report("Checksum mismatch: the downloaded Java archive is damaged", "damaged", /с ошибкой|correctly/, true);
report("Download is incomplete: 5 of 9 bytes", "interrupted", /оборвалась|lost/, true);
report("No launcher inside this file.", "empty", /нет лаунчера|no launcher/, false);
report("Something else", "other", /пришлите ошибку|send this error/, true);

if (
    !canStartOver("Cannot start x") ||
    !canStartOver("Download is incomplete: 5 of 9 bytes") ||
    canStartOver("Request failed: x")
) {
    throw new Error("Wrong decision about starting the download over");
}
if (localize("Cannot start C:\\x\\javaw.exe: Access is denied. (os error 5)", "ru") !== "Cannot start C:\\x\\javaw.exe: Отказано в доступе. (os error 5)" ||
    localize("Cannot start C:\\x\\javaw.exe: Access is denied", "ru") !== "Cannot start C:\\x\\javaw.exe: Отказано в доступе" ||
    localize("Cannot start C:\\x\\javaw.exe: Access is denied. (os error 5)", "en") !== "Cannot start C:\\x\\javaw.exe: Access is denied. (os error 5)") {
    throw new Error("Wrong translation of the technical message");
}
