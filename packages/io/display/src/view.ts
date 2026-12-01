// A machine's screen on the page's canvas, drawn from the words its module publishes (crates/io/devices/src/screen.rs):
// the mode and where the pixels are (in the module's memory, or in the guest's: a frame buffer in VRAM), the virtio
// GPU's cursor, and whether the screen is the GPU worker's (a VirGL GPU: its last picture). For the PC and light machines alike.

/** What the screen is drawn from: the module's memory (its words are there, at `at`) and the guest's. */
export interface ScreenSource {
  memory: WebAssembly.Memory;
  guest: WebAssembly.Memory;
  at: number;
}

export class ScreenView {
  private canvas: HTMLCanvasElement | undefined;
  private frame = 0;
  private image: ImageData | undefined;
  /** the GPU worker's last picture (a VirGL GPU's screen), and the one drawn */
  private picture: ImageBitmap | undefined;
  private pictureShown: ImageBitmap | undefined;
  private cursorKey = "";

  /** `source`: what to draw from, while the machine runs (undefined: nothing). */
  constructor(private readonly source: () => ScreenSource | undefined) {}

  /** Draw on `canvas`, once a frame, until `detach`. */
  attach(canvas: HTMLCanvasElement): void {
    this.canvas = canvas;
    cancelAnimationFrame(this.frame);
    this.draw();
  }

  detach(): void {
    // (never attached: nothing is drawn, and a program has no frames)
    if (this.canvas !== undefined) cancelAnimationFrame(this.frame);
    this.canvas = undefined;
  }

  /** The GPU worker's new picture. */
  show(picture: ImageBitmap): void {
    this.picture?.close();
    this.picture = picture;
  }

  /** The guest takes the pointer's position (its tablet driver runs). */
  get absolutePointer(): boolean {
    const s = this.source();
    if (s === undefined) return true;
    return new Uint32Array(s.memory.buffer, s.at, 8)[7] !== 0;
  }

  screenshot(): Promise<Blob> {
    return new Promise((resolve, reject) => {
      if (this.canvas === undefined) return reject(new Error("the screen is not shown"));
      this.canvas.toBlob((blob) => (blob === null ? reject(new Error("no picture")) : resolve(blob)), "image/png");
    });
  }

  /** Draw what the guest shows, once a frame: the screen's words (from the module) say the mode and where the first
   *  pixel is; the pixels (32 bits, blue first) are copied to the canvas as they are now. */
  private draw(): void {
    const canvas = this.canvas;
    if (canvas === undefined) return;
    this.frame = requestAnimationFrame(() => this.draw());
    const source = this.source();
    if (source === undefined) return;
    const { memory, at } = source;
    const words = new Uint32Array(memory.buffer, at, 17);
    const [, on, width, height, stride, low, bpp] = words;
    // (where the first pixel is: its high half is word 15; word 16 says it is in the guest's memory, a frame buffer in
    // VRAM, and not in the VM's)
    const first = low + words[15] * 2 ** 32;
    const pixels = words[16] !== 0 ? source.guest : memory;
    this.showCursor(memory, words);
    // a VirGL GPU's screen: the renderer worker's last picture
    if (words[14] !== 0 && on !== 0) {
      const picture = this.picture;
      const context = canvas.getContext("2d");
      if (picture === undefined || context === null) return;
      if (canvas.width !== picture.width || canvas.height !== picture.height) {
        canvas.width = picture.width;
        canvas.height = picture.height;
      }
      if (this.pictureShown !== picture) {
        context.drawImage(picture, 0, 0);
        this.pictureShown = picture;
      }
      return;
    }
    this.pictureShown = undefined;
    const context = canvas.getContext("2d");
    if (context === null) return;
    if (on === 0 || width === 0 || height === 0) {
      context.fillStyle = "#000";
      context.fillRect(0, 0, canvas.width, canvas.height);
      return;
    }
    if (canvas.width !== width || canvas.height !== height) {
      canvas.width = width;
      canvas.height = height;
    }
    if (this.image === undefined || this.image.width !== width || this.image.height !== height) {
      this.image = new ImageData(width, height);
    }
    const out = this.image.data;
    const bytes = Math.ceil(bpp / 8);
    const src = new Uint8Array(pixels.buffer, first, stride * (height - 1) + width * bytes);
    for (let y = 0; y < height; y++) {
      let s = y * stride;
      let d = y * width * 4;
      if (bytes >= 3) {
        // blue, green, red (and a byte unused)
        for (let x = 0; x < width; x++, s += bytes, d += 4) {
          out[d] = src[s + 2];
          out[d + 1] = src[s + 1];
          out[d + 2] = src[s];
          out[d + 3] = 255;
        }
      } else {
        // 5-6-5 (16) or 5-5-5 (15) bits, little-endian
        const green = bpp === 16 ? 6 : 5;
        for (let x = 0; x < width; x++, s += 2, d += 4) {
          const v = src[s] | (src[s + 1] << 8);
          out[d] = (((v >> (5 + green)) & 31) * 255) / 31;
          out[d + 1] = (((v >> 5) & ((1 << green) - 1)) * 255) / ((1 << green) - 1);
          out[d + 2] = ((v & 31) * 255) / 31;
          out[d + 3] = 255;
        }
      }
    }
    context.putImageData(this.image, 0, 0);
  }

  /**
   * A virtio GPU's cursor, as the screen's CSS cursor (its image and hot spot): it follows the user's pointer with no
   * delay, as the guest's would (the tablet puts the guest's where the user's is). The guest hiding it hides it.
   * A display without a cursor of its own keeps the page's.
   */
  private showCursor(memory: WebAssembly.Memory, words: Uint32Array): void {
    const canvas = this.canvas!;
    const [shape, visible, hotX, hotY, image, own] = words.subarray(8, 14);
    const key = own === 0 ? "" : shape === 0 ? "-" : `${shape}:${visible}:${hotX}:${hotY}`;
    if (key === this.cursorKey) return;
    this.cursorKey = key;
    if (own === 0 || shape === 0) {
      canvas.style.cursor = "";
      return;
    }
    if (visible === 0) {
      canvas.style.cursor = "none";
      return;
    }
    const side = 64;
    const src = new Uint8Array(memory.buffer, image, side * side * 4);
    const pixels = new ImageData(side, side);
    for (let k = 0; k < side * side * 4; k += 4) {
      pixels.data[k] = src[k + 2];
      pixels.data[k + 1] = src[k + 1];
      pixels.data[k + 2] = src[k];
      pixels.data[k + 3] = src[k + 3];
    }
    const drawn = document.createElement("canvas");
    drawn.width = side;
    drawn.height = side;
    drawn.getContext("2d")!.putImageData(pixels, 0, 0);
    canvas.style.cursor = `url(${drawn.toDataURL()}) ${Math.min(hotX, side - 1)} ${Math.min(hotY, side - 1)}, default`;
  }
}
