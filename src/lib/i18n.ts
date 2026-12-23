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
    if (message.includes("No launcher inside")) return "empty";
    if (message.includes("Launcher stopped")) return "crashed";
    if (message.includes("404")) return "missing";
    if (message.includes("Checksum") || message.includes("incomplete")) return "damaged";
    if (message.includes("Request failed")) return "offline";
    return "other";
}

/** Plain explanations for the player; the technical text is shown below them. */
const errors = {
    ru: {
        missing: "На сервере пока нет файлов Java.",
        damaged: "Java скачалась с ошибкой. Попробуйте ещё раз.",
        offline: "Не удалось связаться с сервером. Проверьте интернет.",
        empty: "Java установлена, но в этом файле нет лаунчера.",
        crashed: "Лаунчер не запустился.",
        other: "Не удалось подготовить Java.",
    },
    en: {
        missing: "The Java files are not on the server yet.",
        damaged: "Java was not downloaded correctly. Please try again.",
        offline: "Cannot reach the server. Check your internet connection.",
        empty: "Java is installed, but this file has no launcher inside.",
        crashed: "The launcher did not start.",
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
        language: "Language",
        minimize: "Minimize",
        close: "Close",
        mb: "MB",
        mbps: "MB/s",
    },
};
