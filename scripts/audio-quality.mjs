import assert from 'node:assert/strict'

// Match site_samples.rs one word at a time, respecting subarray offsets.
export function pcmChecksum(samples) {
  const bits = new Uint32Array(samples.buffer, samples.byteOffset, samples.length)
  let hash = 0xcbf29ce484222325n
  for (let i = 0; i < bits.length; i++) {
    hash = BigInt.asUintN(64, (hash ^ BigInt(bits[i])) * 0x100000001b3n)
  }
  return hash.toString(16).padStart(16, '0')
}

// Natural rain can move more than -40 dB in one sample. Compare the
// wrap with ordinary changes in the 25 ms on either side of the join.
function checkSeam(y, rate, label) {
  const jump = Math.abs(y[0] - y.at(-1))
  if (jump <= 0.01) return
  const n = Math.min(Math.floor(y.length / 2), Math.round(rate * 0.025))
  let power = 0
  for (let i = 1; i <= n; i++) {
    power += (y[i] - y[i - 1]) ** 2 + (y.at(-i) - y.at(-i - 1)) ** 2
  }
  const rms = Math.sqrt(power / (2 * n))
  assert(jump <= 10 ** (-25 / 20) && jump <= 4 * rms,
    label + ' loop discontinuity ' + (20 * Math.log10(jump)).toFixed(2) + ' dB')
}

export function checkChannel(y, rate, looping, label) {
  let fullScale = 0
  for (let i = 0; i < y.length; i++) {
    const magnitude = Math.abs(y[i])
    if (!(magnitude <= 1.00001)) assert.fail(label + ' invalid sample at ' + i)
    fullScale = magnitude >= 0.9999 ? fullScale + 1 : 0
    if (fullScale >= 4) assert.fail(label + ' sustained clipping at ' + i)
    // An isolated excursion returning to the previous level in one frame
    // is a likely glitch. Exclude sharp attacks and noisy neighbours.
    if (i < 4 || i + 4 >= y.length || Math.abs(y[i] - y[i - 1]) < 0.35) continue
    if (Math.abs(y[i - 1] - y[i + 1]) > 0.02) continue
    let neighbour = 0
    for (let j = 1; j <= 3; j++) {
      neighbour = Math.max(neighbour, Math.abs(y[i - j] - y[i - j - 1]), Math.abs(y[i + j] - y[i + j + 1]))
    }
    if (neighbour < 0.02) assert.fail(label + ' isolated impulse at ' + i)
  }
  if (looping) checkSeam(y, rate, label)
}
