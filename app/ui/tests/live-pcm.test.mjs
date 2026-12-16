import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

test("live mic emits 50 ms PCM16-LE packets across render boundaries", () => {
  const packets = [];
  let processor;
  vm.runInNewContext(readFileSync(new URL("../public/live-pcm.js", import.meta.url), "utf8"), {
    AudioWorkletProcessor: class {
      port = { postMessage: (data, transfer) => packets.push(structuredClone(data, { transfer })) };
    },
    registerProcessor(name, Processor) {
      assert.equal(name, "live-pcm");
      processor = new Processor();
    },
  });
  const samples = new Float32Array(2400);
  samples.set([-2, 0, 0.5, 1.5]);
  samples.set([1, -1], 1199);
  for (let i = 0; i < samples.length; i += 128) {
    processor.process([[samples.subarray(i, i + 128)]]);
  }
  assert.deepEqual(packets.map((p) => p.byteLength), [2400, 2400]);
  assert.deepEqual([...new Uint8Array(packets[0], 0, 8)], [1, 128, 0, 0, 0, 64, 255, 127]);
  assert.equal(new DataView(packets[0]).getInt16(2398, true), 32767);
  assert.equal(new DataView(packets[1]).getInt16(0, true), -32767);
});
