<script lang="ts">
    let { percent }: { percent: number | null } = $props();
</script>

<div
    class="bar"
    role="progressbar"
    aria-valuemin="0"
    aria-valuemax="100"
    aria-valuenow={percent ?? undefined}
>
    {#if percent === null}
        <div class="fill waiting"></div>
    {:else}
        <div class="fill" style:width="{percent}%"></div>
        <span>{percent}%</span>
    {/if}
</div>

<style>
    .bar {
        position: relative;
        height: 34px;
        border: 3px solid #000;
        background: #1c1c1c;
        box-shadow:
            inset 3px 3px 0 #0a0a0a,
            0 0 0 2px #6d6d6d;
        overflow: hidden;
    }

    .fill {
        height: 100%;
        background: #5cbf2a;
        box-shadow:
            inset 0 4px 0 #a4f06a,
            inset 0 -5px 0 #357a14;
    }

    /* Splits the bar into blocks, like the experience bar */
    .bar::after {
        content: "";
        position: absolute;
        inset: 0;
        background: repeating-linear-gradient(90deg, transparent 0 14px, rgb(0 0 0 / 45%) 14px 16px);
    }

    .waiting {
        width: 25%;
        animation: slide 1.4s steps(20) infinite alternate;
    }

    @keyframes slide {
        to {
            transform: translateX(300%);
        }
    }

    span {
        position: absolute;
        inset: 0;
        z-index: 1;
        display: grid;
        place-items: center;
        font-size: 17px;
        font-weight: 700;
        text-shadow:
            1px 1px 0 #000,
            -1px -1px 0 #000,
            1px -1px 0 #000,
            -1px 1px 0 #000;
    }
</style>
