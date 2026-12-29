<script lang="ts">
    import { invoke } from "@tauri-apps/api/core";
    import { listen } from "@tauri-apps/api/event";
    import { getCurrentWindow } from "@tauri-apps/api/window";
    import { onMount } from "svelte";

    import "$lib/assets/css/global.css";
    import { version } from "../package.json";
    import logo from "$lib/assets/images/logo.png";
    import ProgressBar from "$lib/components/ui/ProgressBar.svelte";
    import { updateDownloadSpeed, type DownloadSample } from "$lib/download-speed";
    import {
        canReinstall,
        canStartOver,
        canUseInstalled,
        fromSharedLanguage,
        initialLanguage,
        languages,
        localize,
        saveLanguage,
        texts,
        type Language,
        type Stage,
    } from "$lib/i18n";

    let language = $state<Language>(initialLanguage());
    const t = $derived(texts[language]);

    function selectLanguage(next: Language) {
        language = next;
        saveLanguage(next);
        invoke("set_language", { language: next }).catch(console.error);
    }

    /** The language may have been changed in the launcher since the last run. */
    async function loadLanguage() {
        const shared = fromSharedLanguage(await invoke("get_language").catch(() => null));
        if (shared) {
            language = shared;
            saveLanguage(shared);
        } else {
            // The launcher must start in the same language as this window.
            await invoke("set_language", { language }).catch(console.error);
        }
    }

    $effect(() => {
        document.documentElement.lang = language;
    });

    let stage = $state<Stage>("check");
    let percent = $state<number | null>(null);
    let downloaded = $state<{ done: number; total: number; speed: number } | null>(null);
    let error = $state("");

    // Download speed, averaged over at least half a second. The first payload is only a baseline:
    // a resumed download may already contain most of the archive.
    let sample: DownloadSample | null = null;
    let speed = 0;

    // The HTTP library repeats the address at the end of its messages
    const shorten = (message: string) => message.replace(/ for url \([^)]*\)/, "");

    const megabytes = (bytes: number) => (bytes / 1_000_000).toFixed(0);
    const toPercent = (done: number, total: number) =>
        total > 0 ? Math.min(Math.floor((done / total) * 100), 100) : 0;

    let copied = $state(false);

    /** Seconds until the download ends, as a short text. */
    function timeLeft({ done, total, speed }: { done: number; total: number; speed: number }) {
        const seconds = Math.ceil(Math.max(0, total - done) / (speed * 1_000_000));
        return seconds < 90 ? `${seconds} ${t.seconds}` : `${Math.ceil(seconds / 60)} ${t.minutes}`;
    }

    async function copyError() {
        try {
            await navigator.clipboard.writeText(`Haswell.Test Prestarter ${version}\n${error}`);
            copied = true;
        } catch (e) {
            // Clipboard permission can be denied by the WebView; keep the error visible.
            console.error("Cannot copy the error", e);
        }
    }

    /** `onlyInstalled` true starts the launcher with the Java of the installed launcher: nothing is downloaded or replaced. */
    async function startDownload(reinstall = false, fresh = false, onlyInstalled = false) {
        copied = false;
        stage = "check";
        percent = null;
        downloaded = null;
        error = "";
        speed = 0;
        sample = null;
        try {
            await invoke("start_download", { reinstall, fresh, useSystem: true, onlyInstalled });
        } catch (e) {
            error = String(e);
        }
    }

    async function setupListeners(isDisposed: () => boolean): Promise<() => void> {
        const unlisteners: Array<() => void> = [];
        const cleanup = () => {
            for (const unlisten of unlisteners.splice(0)) unlisten();
        };
        const add = async (listener: Promise<() => void>) => {
            const unlisten = await listener;
            // The component may be unmounted while Tauri is registering a listener.
            if (isDisposed()) unlisten();
            else unlisteners.push(unlisten);
        };
        try {
            await add(listen<{ downloaded: number; total: number }>("download-progress", ({ payload }) => {
                const update = updateDownloadSpeed(sample, speed, payload.downloaded, performance.now());
                sample = update.sample;
                speed = update.speed;
                stage = "download";
                percent = toPercent(payload.downloaded, payload.total);
                downloaded = { done: payload.downloaded, total: payload.total, speed };
            }));
            await add(listen<{ processed: number; total: number }>("extract-progress", ({ payload }) => {
                stage = "extract";
                percent = toPercent(payload.processed, payload.total);
                downloaded = null;
            }));
            await add(listen("running", () => {
                stage = "launch";
                percent = 100;
                downloaded = null;
            }));
            await add(listen<string>("error", ({ payload }) => (error = payload)));
            return cleanup;
        } catch (e) {
            cleanup();
            throw e;
        }
    }

    onMount(() => {
        let disposed = false;
        let disposeListeners: (() => void) | undefined;
        const setup = async () => {
            try {
                await loadLanguage();
                if (disposed) return;
                disposeListeners = await setupListeners(() => disposed);
                if (disposed) {
                    disposeListeners();
                    return;
                }
                await startDownload();
            } catch (e) {
                if (!disposed) error = String(e);
            }
        };
        void setup();
        return () => {
            disposed = true;
            disposeListeners?.();
        };
    });
</script>

<main data-tauri-drag-region>
    <div class="languages" role="group" aria-label={t.language}>
        {#each languages as code}
            <button class="mc-button" aria-pressed={language === code} onclick={() => selectLanguage(code)}>
                {code.toUpperCase()}
            </button>
        {/each}
    </div>

    <nav>
        <button class="mc-button" aria-label={t.minimize} onclick={() => getCurrentWindow().minimize()}>_</button>
        <button class="mc-button" aria-label={t.close} onclick={() => invoke("close_app")}>X</button>
    </nav>

    <header data-tauri-drag-region>
        <img data-tauri-drag-region src={logo} alt="" />
        <div data-tauri-drag-region>
            <h1 data-tauri-drag-region>Haswell.Test</h1>
            <p data-tauri-drag-region>Minecraft Launcher</p>
        </div>
    </header>

    <section>
        {#if error}
            <div class="error" role="alert">
                <strong>{t.explain(error)}</strong>
                <small>{localize(shorten(error), language)}</small>
            </div>
            <div class="actions">
                <button class="mc-button" onclick={() => startDownload()}>{t.retry}</button>
                {#if canReinstall(error)}
                    <button class="mc-button" onclick={() => startDownload(true, canStartOver(error))}>{t.reinstall}</button>
                {/if}
                {#if canUseInstalled(error)}
                    <button class="mc-button" onclick={() => startDownload(false, false, true)}>{t.installedJava}</button>
                {/if}
                <button class="mc-button" onclick={() => invoke("open_logs")}>{t.openLogs}</button>
                <button class="mc-button" onclick={copyError}>{copied ? t.copied : t.copy}</button>
            </div>
        {:else}
            <div class="status">
                <span>{t.stages[stage]}</span>
                <small>
                    {#if downloaded}
                        {megabytes(downloaded.done)} / {megabytes(downloaded.total)} {t.mb}
                        {#if downloaded.speed > 0}
                            · {downloaded.speed.toFixed(1)} {t.mbps} · ≈ {timeLeft(downloaded)}
                        {/if}
                    {/if}
                </small>
            </div>
            <ProgressBar {percent} />
        {/if}
    </section>

    <span class="version">v{version.split(".")[0]}</span>
</main>

<style>
    main {
        position: relative;
        display: flex;
        flex-direction: column;
        width: 100vw;
        height: 100vh;
        border: 3px solid #000;
        background:
            radial-gradient(ellipse at 50% 30%, rgb(123 43 168 / 35%), rgb(0 0 0 / 60%)),
            url("$lib/assets/images/dirt.svg");
        image-rendering: pixelated;
    }

    .languages {
        position: absolute;
        top: 8px;
        left: 8px;
        display: flex;
    }

    .languages button {
        width: 34px;
        height: 28px;
        font-size: 13px;
    }

    .languages button[aria-pressed="true"] {
        background: #7b2ba8;
        box-shadow:
            inset 2px 2px 0 #4d156e,
            inset -2px -2px 0 #b864e0;
        color: #ffff9e;
    }

    nav {
        position: absolute;
        top: 8px;
        right: 8px;
        display: flex;
        gap: 6px;
    }

    nav button {
        width: 28px;
        height: 28px;
        font-weight: 700;
    }

    header {
        flex: 1;
        min-height: 0;
        display: flex;
        align-items: center;
        justify-content: center;
        gap: 20px;
        padding-top: 12px;
    }

    img {
        width: clamp(72px, 19vw, 92px);
        height: clamp(72px, 19vw, 92px);
        flex-shrink: 0;
        image-rendering: auto;
        filter: drop-shadow(5px 5px 0 rgb(0 0 0 / 55%));
    }

    h1 {
        /* Smaller in a narrow window, never under the buttons in the corner */
        font-size: clamp(30px, 8.2vw, 42px);
        white-space: nowrap;
        line-height: 1;
        letter-spacing: 0;
        text-shadow: 3px 3px 0 #000;
        font-weight: 800;
    }

    header p {
        margin-top: 10px;
        color: #ffb52e;
        font-size: 17px;
        text-shadow: 1px 1px 0 #000;
    }


    section {
        flex-shrink: 0;
        min-height: 108px;
        padding: 12px 16px 5px;
        border-top: 3px solid #000;
        background: rgb(0 0 0 / 55%);
        display: flex;
        flex-direction: column;
        justify-content: center;
        gap: 8px;
    }

    .status {
        display: flex;
        justify-content: space-between;
        align-items: baseline;
        gap: 12px;
        font-size: 16px;
        text-shadow: 1px 1px 0 #000;
    }

    small {
        font-size: 14px;
        color: #fff;
    }

    .error {
        display: flex;
        flex-direction: column;
        gap: 4px;
        line-height: 1.35;
        text-align: center;
        overflow-wrap: anywhere;
        user-select: text;
    }

    .error strong {
        color: #ff8a8a;
        font-size: 14px;
    }

    .error small {
        color: #cfcfcf;
        font-size: 11px;
        /* Long paths must never push the buttons out of the window */
        display: -webkit-box;
        -webkit-box-orient: vertical;
        -webkit-line-clamp: 3;
        line-clamp: 3;
        overflow: hidden;
    }

    .actions {
        display: flex;
        flex-wrap: wrap;
        justify-content: center;
        gap: 4px 5px;
    }

    .actions button {
        padding: 2px 7px;
        font-size: 12px;
    }

    .version {
        position: absolute;
        right: 6px;
        bottom: 1px;
        font-size: 10px;
        color: #9a9a9a;
    }
</style>
