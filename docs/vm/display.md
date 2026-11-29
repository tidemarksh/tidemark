# Screen and 3D

The machine tab shows the **Screen** or the **Terminal**. **Fit to window**, **Full screen**, **Screenshot** and
**Paste text** are in the toolbar.

Keys are sent by position, so the guest's keyboard layout applies. The mouse is an absolute tablet.

## Screen devices

| Device | Guest gets                                                                                     |
| ------ | ---------------------------------------------------------------------------------------------- |
| VGA    | QEMU's standard VGA                                                                            |
| virtio | a 2D virtio GPU                                                                                |
| virgl  | a 3D virtio GPU: OpenGL through WebGL2, and Vulkan through WebGPU when the browser supports it |

3D needs Mesa in the guest. Desktops without 3D are drawn by the CPU and are slow.
