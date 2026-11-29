# The screen

A machine's tab shows its **screen** or its **terminal** (the serial port or the virtio console): switch with the
buttons at the top. **Fit to window**, **Full screen** and **Screenshot** are there too, and **Paste text** types
text into the guest.

The keyboard goes to the guest while the screen has the focus, by key position (the guest's keyboard layout
applies). The mouse is a tablet: the pointer is where you point.

## Screen devices

| Device | What the guest gets                                                                                                                                                                     |
| ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| VGA    | QEMU's standard VGA: what firmware and installers use                                                                                                                                   |
| virtio | a virtio GPU in 2D: a modern display with its cursor                                                                                                                                    |
| virgl  | a virtio GPU with 3D: the guest's OpenGL (Mesa's virgl driver), drawn with your browser's WebGL2; and its Vulkan (Mesa's Venus driver), drawn with WebGPU, where the browser has WebGPU |

3D needs the guest's Mesa (Debian, Ubuntu and Arch have it). A machine that runs a desktop without 3D draws it with
the processor, which is slow here.
