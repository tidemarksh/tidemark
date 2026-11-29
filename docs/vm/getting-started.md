# Getting started

1. Import a cloud image on the **Storage** page: Debian's or Ubuntu's (`genericcloud` or `cloudimg`, qcow2 or raw),
   from a file, or from a URL through the relay.
2. **Create VM**, **From a cloud image**: choose the image, a size (Small, Medium, Large), a user name and a
   password or an SSH key.
3. Start it. The machine opens in a tab of its own. It boots through UEFI; cloud-init sets up the user on the first
   boot.
4. Log in on the terminal or the screen.

To reach the internet from the machine, the app needs a relay: set its address on the **Networks** page
([network.md](network.md)).
