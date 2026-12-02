// Lining up the pages of two versions of a document: which page of one is
// which of the other, which were added or removed. Pure functions.

/** One step of the alignment: a pair of pages, or a page on one side only. */
export interface AlignedPair {
  /** Index into the first list, absent for a page only in the second (added). */
  left?: number;
  /** Index into the second list, absent for a page only in the first (removed). */
  right?: number;
  /** How different the pair looks, 0 (the same) to 1; 1 for a page on one side only. */
  distance: number;
}

/** What leaving a page unpaired costs: a pair more different than this is better as one removed and one added. */
export const GAP_COST = 0.35;

/** Beyond this many cells (pages x pages) pages are paired by position, to keep it quick. */
export const MAX_CELLS = 1_000_000;

/**
 * Needleman-Wunsch over the two lists: the cheapest way to turn one into the
 * other, a pair costing `distance(i, j)` and a page left unpaired GAP_COST.
 * Unlike a longest common subsequence, pages that changed stay paired with
 * their old version instead of showing as removed and added.
 */
export function alignPages(leftCount: number, rightCount: number, distance: (i: number, j: number) => number): AlignedPair[] {
  if (leftCount * rightCount > MAX_CELLS) {
    const pairs: AlignedPair[] = [];
    for (let k = 0; k < Math.max(leftCount, rightCount); k++) {
      if (k < leftCount && k < rightCount) pairs.push({ left: k, right: k, distance: distance(k, k) });
      else if (k < leftCount) pairs.push({ left: k, distance: 1 });
      else pairs.push({ right: k, distance: 1 });
    }
    return pairs;
  }
  const width = rightCount + 1;
  const cost = new Float64Array((leftCount + 1) * width);
  const step = new Uint8Array((leftCount + 1) * width); // 0 pair, 1 left only, 2 right only
  const memo = new Float64Array(leftCount * rightCount).fill(-1);
  const d = (i: number, j: number) => {
    const at = i * rightCount + j;
    if (memo[at]! < 0) memo[at] = distance(i, j);
    return memo[at]!;
  };
  for (let i = 1; i <= leftCount; i++) {
    cost[i * width] = i * GAP_COST;
    step[i * width] = 1;
  }
  for (let j = 1; j <= rightCount; j++) {
    cost[j] = j * GAP_COST;
    step[j] = 2;
  }
  for (let i = 1; i <= leftCount; i++) {
    for (let j = 1; j <= rightCount; j++) {
      const pair = cost[(i - 1) * width + j - 1]! + d(i - 1, j - 1);
      const removed = cost[(i - 1) * width + j]! + GAP_COST;
      const added = cost[i * width + j - 1]! + GAP_COST;
      const best = Math.min(pair, removed, added);
      cost[i * width + j] = best;
      step[i * width + j] = best === pair ? 0 : best === removed ? 1 : 2;
    }
  }
  const pairs: AlignedPair[] = [];
  let i = leftCount;
  let j = rightCount;
  while (i > 0 || j > 0) {
    const s = i > 0 && j > 0 ? step[i * width + j]! : i > 0 ? 1 : 2;
    if (s === 0) {
      pairs.push({ left: i - 1, right: j - 1, distance: d(i - 1, j - 1) });
      i--;
      j--;
    } else if (s === 1) {
      pairs.push({ left: i - 1, distance: 1 });
      i--;
    } else {
      pairs.push({ right: j - 1, distance: 1 });
      j--;
    }
  }
  return pairs.reverse();
}

/** How different two fingerprints are: the mean absolute difference of their values, 0 to 1. */
export function fingerprintDistance(a: Float32Array, b: Float32Array): number {
  const n = Math.min(a.length, b.length);
  if (n === 0) return 1;
  let sum = 0;
  for (let k = 0; k < n; k++) sum += Math.abs(a[k]! - b[k]!);
  return sum / n;
}
