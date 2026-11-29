/** What the guest agent needs in a cloud image's first boot (cloud-init, after a seed's own user-data): the package,
 *  and the service started (later boots start it when its port appears). */
export const AGENT_CONFIG = "packages:\n  - qemu-guest-agent\nruncmd:\n  - [systemctl, start, qemu-guest-agent]\n";
