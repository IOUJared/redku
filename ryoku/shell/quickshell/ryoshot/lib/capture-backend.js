// The Quickshell wl_output screencopy context is bypassed when the caller asks
// for the grim path (RYOSHOT_FORCE_FALLBACK=1).
function shouldUseGrim(setting) {
    return setting === "1";
}

if (typeof module !== "undefined" && module.exports) {
    module.exports = { shouldUseGrim };
}
