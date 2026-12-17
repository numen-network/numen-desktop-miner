const fields = ['duty', 'stop', 'power', 'batch', 'batchFactor', 'performance', 'controlMode', 'initialClock', 'coreClock', 'clockMode', 'target', 'protect', 'resume'];
function applyAll(settings, devices, key) {
    const profiles = { ...settings.gpuProfiles };
    const common = Object.fromEntries(fields.filter(k => settings[k] !== undefined).map(k => [k, settings[k]]));
    for (const k of new Set([...Object.keys(profiles), ...devices.map(key)]))
        profiles[k] = { ...profiles[k], ...common };
    return { ...settings, gpuProfiles: profiles };
}
module.exports = { applyAll };
