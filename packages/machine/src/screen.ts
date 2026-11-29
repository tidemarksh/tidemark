// A machine's screen on a canvas, with the keyboard and the pointer: what the app's machine page and the SDK both do.

import type { Machine } from "./machine.ts";

/** Draw the machine's screen on `canvas` and send it the keys pressed and the pointer moved there. Returns a function
 *  that stops sending them. */
export function attachScreen(machine: Machine, canvas: HTMLCanvasElement): () => void {
  machine.display.attach(canvas);
  if (canvas.tabIndex < 0) canvas.tabIndex = 0;
  // (motion of the captured pointer not yet sent: what is left of a pixel after scaling to the screen)
  let rest = { x: 0, y: 0 };
  const pointer = (event: PointerEvent) => {
    const box = canvas.getBoundingClientRect();
    if (document.pointerLockElement === canvas) {
      // the guest takes motion only (a PS/2 mouse): the browser's Esc lets the pointer go
      rest = {
        x: rest.x + (event.movementX * canvas.width) / box.width,
        y: rest.y + (event.movementY * canvas.height) / box.height,
      };
      const [dx, dy] = [Math.trunc(rest.x), Math.trunc(rest.y)];
      rest = { x: rest.x - dx, y: rest.y - dy };
      machine.input.move(dx, dy, event.buttons);
      return;
    }
    if (!machine.display.absolutePointer) {
      if (event.type === "pointerdown") void canvas.requestPointerLock();
      return;
    }
    const x = Math.round(((event.clientX - box.left) * canvas.width) / box.width);
    const y = Math.round(((event.clientY - box.top) * canvas.height) / box.height);
    machine.input.pointer(x, y, event.buttons);
  };
  const key = (down: boolean) => (event: KeyboardEvent) => {
    event.preventDefault();
    machine.input.key(event.code, down);
  };
  const keyDown = key(true);
  const keyUp = key(false);
  const wheel = (event: WheelEvent) => machine.input.wheel(event.deltaY);
  const blur = () => machine.input.releaseAll();
  canvas.addEventListener("keydown", keyDown);
  canvas.addEventListener("keyup", keyUp);
  canvas.addEventListener("pointermove", pointer);
  canvas.addEventListener("pointerdown", pointer);
  canvas.addEventListener("pointerup", pointer);
  canvas.addEventListener("wheel", wheel);
  canvas.addEventListener("blur", blur);
  return () => {
    canvas.removeEventListener("keydown", keyDown);
    canvas.removeEventListener("keyup", keyUp);
    canvas.removeEventListener("pointermove", pointer);
    canvas.removeEventListener("pointerdown", pointer);
    canvas.removeEventListener("pointerup", pointer);
    canvas.removeEventListener("wheel", wheel);
    canvas.removeEventListener("blur", blur);
  };
}
