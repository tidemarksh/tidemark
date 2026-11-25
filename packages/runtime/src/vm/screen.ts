// The GPU worker's screen: the canvas the renderers draw the scanout on, and the pictures sent to the page (which
// shows them). The OpenGL renderer draws on the canvas's WebGL2 context itself; each picture it draws goes to the
// page from here.

import type { GpuMessage } from "./shared.ts";

export class Screen {
  /** the canvas, given to the renderer that draws on it (its size is the scanout's) */
  readonly canvas = new OffscreenCanvas(1280, 800);

  constructor(private readonly post: (message: GpuMessage, transfer?: Transferable[]) => void) {}

  /** Size the canvas as the scanout, let `draw` draw it, and send the picture to the page; nothing if `draw` did not. */
  show(width: number, height: number, draw: () => boolean): void {
    if (this.canvas.width !== width || this.canvas.height !== height) {
      this.canvas.width = width;
      this.canvas.height = height;
    }
    if (!draw()) return;
    const picture = this.canvas.transferToImageBitmap();
    this.post({ type: "frame", picture }, [picture]);
  }
}
