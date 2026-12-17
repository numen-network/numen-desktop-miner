const {test}=require('node:test'); const assert=require('node:assert/strict');
const {normalizeThermal,validateThermal}=require('../desktop/thermal.cjs');
test('default profile passes numeric validation',()=>{const p=normalizeThermal({target:75,protect:80});assert.deepEqual(p,{target:75,protect:80,stop:80,resume:72});validateThermal(p);});
test('legacy strings and derived fields migrate',()=>{const p=normalizeThermal({target:'75',protect:'80',stop:95,resume:60});validateThermal(p);assert.equal(p.resume,72);assert.equal(p.stop,80);});
test('all supported temperatures and invalid legacy combinations',()=>{for(let t=40;t<=100;t++)for(let q=40;q<=100;q++)validateThermal(normalizeThermal({target:t,protect:q}));});
test('unsafe raw settings rejected',()=>{assert.throws(()=>validateThermal({target:81,protect:86,stop:86,resume:78}));assert.throws(()=>validateThermal({target:75,protect:79,stop:79,resume:72}));});
