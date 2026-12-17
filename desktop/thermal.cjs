// Canonical desktop GPU settings. Legacy derived fields never override user settings.
function normalizeThermal(p = {}) {
    const bounded = (v, fallback, min, max) => { const n = v == null || v === '' ? NaN : Number(v); return Math.max(min, Math.min(max, Number.isFinite(n) ? Math.round(n) : fallback)); };
    const target = bounded(p.target, 75, 50, 80);
    const protect = bounded(p.protect, 80, target + 5, 85);
    return {...p, target, protect, stop: protect, resume: target - 3};
}
function validateThermal(p) {
    const {target:t, protect:q, stop:z, resume:r} = p;
    if (![t,q,z,r].every(Number.isInteger) || t < 50 || t > 80 || q < t+5 || q > 85 || z !== q || r !== t-3) throw Error('Invalid GPU thermal settings');
}
module.exports = {normalizeThermal, validateThermal};
