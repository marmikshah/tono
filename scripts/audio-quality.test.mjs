import test from 'node:test'
import assert from 'node:assert/strict'
import { checkChannel, pcmChecksum } from './audio-quality.mjs'

test('PCM checksums preserve signed zero and use only the supplied channel view', () => {
  const y = new Float32Array([1, -0, 2])
  assert.equal(pcmChecksum(y.subarray(1, 2)), pcmChecksum(new Float32Array([-0])))
  assert.notEqual(pcmChecksum(y.subarray(1, 2)), pcmChecksum(new Float32Array([0])))
})

test('the catalog check locates invalid samples, flat tops and isolated impulses', () => {
  const y = new Float32Array(32)
  const inspect = () => checkChannel(y, 48000, false, 'fixture')
  y[8] = NaN
  assert.throws(inspect, /invalid sample at 8/)
  y[8] = 0.8
  assert.throws(inspect, /isolated impulse at 8/)
  y.fill(0.8, 8)
  inspect()
  y.fill(1, 8, 12)
  assert.throws(inspect, /sustained clipping/)
})

test('loops distinguish a quiet discontinuity from an ordinary change in noisy audio', () => {
  const y = new Float32Array(4800)
  y[0] = 0.03
  const inspect = () => checkChannel(y, 48000, true, 'fixture')
  assert.throws(inspect, /loop discontinuity/)
  for (let i = 0; i < y.length; i += 2) y[i] = 0.03
  inspect()
  y[0] = 0.2
  assert.throws(inspect, /loop discontinuity/)
})
