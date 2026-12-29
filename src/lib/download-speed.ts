export type DownloadSample = { time: number; bytes: number };
export type SpeedUpdate = { sample: DownloadSample; speed: number };

/**
 * Update a download-speed sample without counting bytes that were already present when the
 * listener started. A backwards counter means a new/restarted download, so it starts a new sample.
 */
export function updateDownloadSpeed(
    sample: DownloadSample | null,
    previousSpeed: number,
    downloaded: number,
    now: number,
): SpeedUpdate {
    if (sample === null || downloaded < sample.bytes || now < sample.time) {
        return { sample: { time: now, bytes: downloaded }, speed: 0 };
    }

    const seconds = (now - sample.time) / 1000;
    if (seconds < 0.5) {
        return { sample, speed: previousSpeed };
    }

    const delta = Math.max(0, downloaded - sample.bytes);
    return {
        sample: { time: now, bytes: downloaded },
        speed: delta / seconds / 1_000_000,
    };
}
