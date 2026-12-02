// What the engine's workers hold: each runs the wasm modules, whose memory
// grows as documents are read and edited and is never given back while the
// worker lives. Stopping an idle worker is the only way to free it.

import { editWorkerMemory, restartIdleWorker } from "./pdfrs-worker-client";
import { poolMemory, stopIdleWorkers } from "./preview-worker-pool";

/** The workers running and their wasm memory together, in bytes (as of their last answers). */
export function engineMemory(): { workers: number; wasmBytes: number } {
  const pool = poolMemory();
  const edits = editWorkerMemory();
  return { workers: pool.workers + (edits > 0 ? 1 : 0), wasmBytes: pool.wasmBytes + edits };
}

/**
 * Stops the workers that have nothing in hand (the preview pool's, and the
 * one that does the edits), giving their memory back; they start again
 * when needed. Returns how many bytes of wasm memory that was.
 */
export function releaseEngineMemory(): number {
  const before = engineMemory().wasmBytes;
  stopIdleWorkers();
  restartIdleWorker();
  return before - engineMemory().wasmBytes;
}
