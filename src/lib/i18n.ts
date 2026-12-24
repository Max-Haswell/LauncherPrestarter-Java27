export const languages = ["ru", "en"] as const;
export type Language = (typeof languages)[number];
export type Stage = "check" | "download" | "extract" | "launch";

const STORAGE_KEY = "language";

/** The language chosen in the launcher or here. Languages without a translation get the closest one. */
export function fromSharedLanguage(code: unknown): Language | undefined {
    if (typeof code !== "string" || !code) return undefined;
    return ["ru", "uk", "be"].includes(code) ? "ru" : "en";
}

/** The player's earlier choice, otherwise the language of the system. */
export function initialLanguage(): Language {
    const saved = localStorage.getItem(STORAGE_KEY);
    return languages.find((code) => code === saved) ?? (navigator.language.startsWith("ru") ? "ru" : "en");
}

export function saveLanguage(language: Language) {
    localStorage.setItem(STORAGE_KEY, language);
}

function errorKind(message: string) {
    if (message.includes("Cannot replace the old Java")) return "busy";
    if (message.includes("disk space")) return "space";
    if (message.includes("signature")) return "untrusted";
    if (message.includes("No launcher inside")) return "empty";
    if (message.includes("404 Not Found")) return "missing";
    if (message.includes("Checksum")) return "damaged";
    if (message.includes("incomplete")) return "interrupted";
    if (message.includes("Request failed")) return "offline";
    return "other";
}

/** Downloading Java again can only help with problems of Java itself. */
export function canReinstall(message: string) {
    return ["damaged", "other"].includes(errorKind(message));
}

/** Plain explanations for the player; the technical text is shown below them. */
const errors = {
    ru: {
        missing: "На сервере пока нет файлов Java.",
        damaged: "Java скачалась с ошибкой. Попробуйте ещё раз.",
        offline: "Не удалось связаться с сервером. Проверьте интернет.",
        empty: "Java установлена, но в этом файле нет лаунчера.",
        busy: "Java занята. Закройте лаунчер и игру и повторите.",
        interrupted: "Связь оборвалась. Проверьте интернет и повторите: загрузка продолжится.",
        space: "Не хватает места на диске. Освободите немного и повторите.",
        untrusted: "Файлы Java на сервере не прошли проверку. Сообщите администрации.",
        other: "Не удалось подготовить Java.",
    },
    en: {
        missing: "The Java files are not on the server yet.",
        damaged: "Java was not downloaded correctly. Please try again.",
        offline: "Cannot reach the server. Check your internet connection.",
        empty: "Java is installed, but this file has no launcher inside.",
        busy: "Java is in use. Close the launcher and the game, then retry.",
        interrupted: "The connection was lost. Retry to continue the download.",
        space: "Not enough disk space. Free up some and try again.",
        untrusted: "The Java files on the server failed the check. Tell the administration.",
        other: "Could not prepare Java.",
    },
};

export const texts = {
    ru: {
        stages: {
            check: "Проверка обновлений...",
            download: "Загрузка Java 27...",
            extract: "Распаковка Java 27...",
            launch: "Запуск лаунчера...",
        },
        explain: (message: string) => errors.ru[errorKind(message)],
        retry: "Повторить",
        reinstall: "Переустановить Java",
        openLogs: "Папка с логами",
        copy: "Скопировать ошибку",
        copied: "Скопировано",
        seconds: "с",
        minutes: "мин",
        language: "Язык",
        minimize: "Свернуть",
        close: "Закрыть",
        mb: "МБ",
        mbps: "МБ/с",
    },
    en: {
        stages: {
            check: "Checking for updates...",
            download: "Downloading Java 27...",
            extract: "Unpacking Java 27...",
            launch: "Starting the launcher...",
        },
        explain: (message: string) => errors.en[errorKind(message)],
        retry: "Retry",
        reinstall: "Reinstall Java",
        openLogs: "Log folder",
        copy: "Copy error",
        copied: "Copied",
        seconds: "s",
        minutes: "min",
        language: "Language",
        minimize: "Minimize",
        close: "Close",
        mb: "MB",
        mbps: "MB/s",
    },
};
