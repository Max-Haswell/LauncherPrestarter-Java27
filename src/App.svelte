<script lang="ts">
    import { invoke } from "@tauri-apps/api/core";
    import { listen } from "@tauri-apps/api/event";
    import { getCurrentWindow } from "@tauri-apps/api/window";
    import { onMount } from "svelte";

    import "$lib/assets/css/global.css";
    import logo from "$lib/assets/images/logo.png";
    import ProgressBar from "$lib/components/ui/ProgressBar.svelte";

    type Stage = "check" | "download" | "extract" | "launch";

    const titles: Record<Stage, string> = {
        check: "Проверка обновлений...",
        download: "Загрузка Java 27...",
        extract: "Распаковка Java 27...",
        launch: "Запуск лаунчера...",
    };

    let stage = $state<Stage>("check");
    let percent = $state<number | null>(null);
    let details = $state("");
    let error = $state("");

    // Download speed, averaged over at least half a second
    let sample = { time: 0, bytes: 0 };
    let speed = "";

    /** A plain explanation for the player; the technical text is shown below it. */
    function explain(message: string): string {
        if (message.includes("404")) return "На сервере пока нет файлов Java.";
        if (message.includes("Checksum") || message.includes("incomplete"))
            return "Java скачалась с ошибкой. Попробуйте ещё раз.";
        if (message.includes("Request failed"))
            return "Не удалось связаться с сервером. Проверьте интернет.";
        return "Не удалось подготовить Java.";
    }

    // The HTTP library repeats the address at the end of its messages
    const shorten = (message: string) => message.replace(/ for url \([^)]*\)/, "");

    const megabytes = (bytes: number) => (bytes / 1_000_000).toFixed(0);
    const toPercent = (done: number, total: number) =>
        total > 0 ? Math.min(Math.floor((done / total) * 100), 100) : 0;

    async function startDownload() {
        stage = "check";
        percent = null;
        details = error = speed = "";
        sample = { time: performance.now(), bytes: 0 };
        try {
            await invoke("start_download");
        } catch (e) {
            error = String(e);
        }
    }

    async function setupListeners() {
        await listen<{ downloaded: number; total: number }>("download-progress", ({ payload }) => {
            const { downloaded, total } = payload;
            const seconds = (performance.now() - sample.time) / 1000;
            if (seconds >= 0.5) {
                speed = ` · ${((downloaded - sample.bytes) / seconds / 1_000_000).toFixed(1)} МБ/с`;
                sample = { time: performance.now(), bytes: downloaded };
            }
            stage = "download";
            percent = toPercent(downloaded, total);
            details = `${megabytes(downloaded)} / ${megabytes(total)} МБ${speed}`;
        });
        await listen<{ processed: number; total: number }>("extract-progress", ({ payload }) => {
            stage = "extract";
            percent = toPercent(payload.processed, payload.total);
            details = "";
        });
        await listen("running", () => {
            stage = "launch";
            percent = 100;
            details = "";
        });
        await listen<string>("error", ({ payload }) => (error = payload));
        await listen("done", () => invoke("close_app"));
    }

    onMount(() => {
        setupListeners().then(startDownload);
    });
</script>

<main data-tauri-drag-region>
    <nav>
        <button class="mc-button" aria-label="Свернуть" onclick={() => getCurrentWindow().minimize()}>_</button>
        <button class="mc-button" aria-label="Закрыть" onclick={() => invoke("close_app")}>X</button>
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
                <strong>{explain(error)}</strong>
                <small>{shorten(error)}</small>
            </div>
            <button class="mc-button retry" onclick={startDownload}>Повторить</button>
        {:else}
            <div class="status">
                <span>{titles[stage]}</span>
                <small>{details}</small>
            </div>
            <ProgressBar {percent} />
        {/if}
    </section>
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
        width: 92px;
        height: 92px;
        image-rendering: auto;
        filter: drop-shadow(5px 5px 0 rgb(0 0 0 / 55%));
    }

    h1 {
        font-family: "Pixelify Sans", monospace;
        font-size: 44px;
        line-height: 1;
        letter-spacing: 1px;
        text-shadow:
            3px 3px 0 #7b2ba8,
            6px 6px 0 #000;
    }

    header p {
        margin-top: 10px;
        color: #ffb52e;
        font-size: 18px;
        text-shadow: 2px 2px 0 #000;
    }

    /* Grows with the error text, so that it never needs scrolling */
    section {
        flex-shrink: 0;
        min-height: 108px;
        padding: 12px 20px 14px;
        border-top: 3px solid #000;
        background: rgb(0 0 0 / 55%);
        display: flex;
        flex-direction: column;
        justify-content: center;
        gap: 10px;
    }

    .status {
        display: flex;
        justify-content: space-between;
        align-items: baseline;
        gap: 12px;
        font-size: 19px;
        text-shadow: 2px 2px 0 #000;
    }

    small {
        font-size: 16px;
        color: #cfcfcf;
    }

    /* A regular font: long messages are hard to read in the pixel one */
    .error {
        display: flex;
        flex-direction: column;
        gap: 4px;
        font-family: "Segoe UI", system-ui, sans-serif;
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
    }

    .retry {
        align-self: center;
        padding: 4px 28px;
        font-size: 16px;
    }
</style>
