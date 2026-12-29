export const languages = ["ru", "en"] as const;
export type Language = (typeof languages)[number];
export type Stage = "check" | "download" | "extract" | "launch";

const STORAGE_KEY = "language";

/** The language chosen in the launcher or here. Languages without a translation get the closest one. */
export function fromSharedLanguage(code: unknown): Language | undefined {
    if (typeof code !== "string" || !code.trim()) return undefined;
    // The launcher may write a regional locale such as `ru-RU` or `uk_UA`.
    // Compare its base language just as the browser's `navigator.language` is handled below.
    const base = code.trim().toLowerCase().split(/[-_]/, 1)[0];
    return ["ru", "uk", "be"].includes(base) ? "ru" : "en";
}

/** The player's earlier choice, otherwise the language of the system. */
export function initialLanguage(): Language {
    let saved: string | null = null;
    try {
        saved = localStorage.getItem(STORAGE_KEY);
    } catch {
        // A restricted WebView can disable storage; the shared language file still works.
    }
    return languages.find((code) => code === saved) ?? (navigator.language.toLowerCase().startsWith("ru") ? "ru" : "en");
}

export function saveLanguage(language: Language) {
    try {
        localStorage.setItem(STORAGE_KEY, language);
    } catch {
        // Do not prevent the UI or the Tauri language command when storage is unavailable.
    }
}

/** Technical messages of the prestarter in the language of the window. */
export function localize(message: string, language: Language) {
    if (language !== "ru") return message;
    return message
        .replaceAll(": Access is denied.", ": Отказано в доступе.")
        .replaceAll("Access is denied. (os error 5)", "Отказано в доступе. (os error 5)")
        .replaceAll("Access is denied", "Отказано в доступе");
}

const kinds = [
    ["Cannot replace the old Java", "busy"],
    ["Cannot move Java into place", "busy"],
    ["Cannot unpack", "locked"],
    ["Cannot start the launcher", "nostart"],
    ["Cannot start", "locked"],
    ["Cannot use the folder", "access"],
    ["disk space", "space"],
    ["signature", "untrusted"],
    ["No launcher inside", "empty"],
    ["404 Not Found", "missing"],
    ["Checksum", "damaged"],
    ["incomplete", "interrupted"],
    ["Request failed", "offline"],
] as const;

export type ErrorKind = (typeof kinds)[number][1] | "other";

/** The Java of an installed launcher can still start it: the window offers to use it, without downloading anything. */
export function canUseInstalled(message: string) {
    return ["access", "locked", "nostart", "damaged", "busy", "interrupted", "offline", "missing", "untrusted", "other"].includes(
        errorKind(message),
    );
}

export function errorKind(message: string): ErrorKind {
    return kinds.find(([text]) => message.includes(text))?.[1] ?? "other";
}

/** Downloading Java again can help with damaged or interrupted downloads and Java itself. */
export function canReinstall(message: string) {
    return ["damaged", "interrupted", "locked", "nostart", "other"].includes(errorKind(message));
}

/** An unfinished download may be the reason of the error: offer to start it from the beginning. */
export function canStartOver(message: string) {
    return ["damaged", "interrupted", "locked", "nostart", "other"].includes(errorKind(message));
}

/** Plain explanations for the player; the technical text is shown below them. */
const errors = {
    ru: {
        missing: "Сервер вернул 404 при получении файлов Java. Проверьте адрес сервера и опубликованные файлы.",
        damaged: "Java скачалась с ошибкой. Попробуйте ещё раз.",
        offline: "Не удалось связаться с сервером. Проверьте интернет.",
        empty: "Java установлена, но в этом файле нет лаунчера.",
        busy: "Java сейчас занята. Закройте лаунчер и игру и нажмите «Повторить».",
        interrupted: "Связь оборвалась. Проверьте интернет и повторите: загрузка продолжится.",
        space: "Не хватает места на диске. Освободите немного и повторите.",
        untrusted: "Файлы Java на сервере не прошли проверку. Сообщите администрации.",
        nostart: "Лаунчер не запустился. Нажмите «Повторить» или «Переустановить Java».",
        locked: "Не удалось записать файлы Java. Закройте игру и нажмите «Переустановить Java» или «Повторить». Если ошибка повторится, пришлите лог.",
        access: "Нет доступа к папке игры. Нажмите «Повторить»: престартер попытается использовать другую доступную папку. Если ошибка повторится, предоставьте права на запись или запустите установку от имени администратора.",
        other: "Не удалось подготовить Java. Нажмите «Повторить»; если не поможет, пришлите ошибку администрации.",
    },
    en: {
        missing: "The server returned 404 while fetching Java files. Check the server address and published files.",
        damaged: "Java was not downloaded correctly. Please try again.",
        offline: "Cannot reach the server. Check your internet connection.",
        empty: "Java is installed, but this file has no launcher inside.",
        busy: "The Java files are in use. Close the game and press Retry: the rest is done for you.",
        interrupted: "The connection was lost. Retry to continue the download.",
        space: "Not enough disk space. Free up some and try again.",
        untrusted: "The Java files on the server failed the check. Tell the administration.",
        nostart: "The launcher did not start. Press Retry or “Reinstall Java”.",
        locked: "Could not write the Java files. Close the game and press “Reinstall Java” or Retry. If it persists, send the log.",
        access: "No access to the game folder. Press Retry: the prestarter will try another available folder. If it persists, grant write permission or run the installation as administrator.",
        other: "Could not prepare Java. Press Retry; if that does not help, send this error to the administration.",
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
        installedJava: "Запустить с установленной Java",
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
        installedJava: "Start with installed Java",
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
