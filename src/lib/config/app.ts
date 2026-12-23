export const appConfig = {
    name: "GravitLauncher Prestarter",
    version: "2.1.0",
    download: {
        speedSamples: 30,
        initialDelay: 100
    }
};

export const tauriCommands = {
    startDownload: "start_download",
    closeApp: "close_app"
};

export const tauriEvents = {
    downloadProgress: "download-progress",
    extractProgress: "extract-progress",
    error: "error",
    running: "running",
    done: "done"
};