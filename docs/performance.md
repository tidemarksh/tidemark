# Performance

How fast a guest runs in Tidemark, next to the same guest on QEMU on the same computer: with KVM (the processor's own
virtualization: the host's speed) and with TCG (QEMU's translator, the way QEMU runs a guest without virtualization).
Tidemark runs in the browser's sandbox, its translated code is WebAssembly, and nothing runs outside the page.

## Conditions

- One guest: Debian 13's cloud image (`debian-13-genericcloud-amd64`) with `qemu-guest-agent` installed and
  cloud-init's state cleared, so that every machine made from it boots as a first boot with nothing to install.
- Every machine: x86-64, 2 processors, 2048 MiB, UEFI, a virtio disk over the image, cloud-init's NoCloud seed (a user,
  nothing else).
- QEMU 11.1.2, `q35`; KVM with `-cpu host`, TCG with `-accel tcg,thread=multi -cpu max`.
- Tidemark: the SDK in a page of headless Chromium 155, the PC machine (`x86_64-q35`) and the light machine
  (`x86_64-light`, which boots the same image on Tidemark's own kernel instead of emulating a PC).
- The computer: AMD Ryzen AI MAX+ 395 (16 cores, 32 threads), 123 GiB of memory for Linux, Linux 7.2. No other machine ran
  meanwhile.
- Times are wall clock from the host: the boot from the machine's start, each command through the guest agent (from
  the request to its end, to about 10 ms). Two runs each; a range is their two values.

## Results

| Seconds                                | KVM     | QEMU TCG  | Tidemark PC | Tidemark light |
| -------------------------------------- | ------- | --------- | ----------- | -------------- |
| boot to the login prompt               | 37      | 74–75     | 60–61       | 26–30          |
| boot to the guest agent's first answer | 37      | 75        | 56          | 23–27          |
| `sha256sum` of 20 MB                   | 0.2     | 0.43      | 0.46–0.72   | 0.52–0.73      |
| Perl: a sum over 3,000,000 numbers     | 0.2     | 1.05      | 1.10–1.11   | 0.95           |
| `seq 100000 \| sort -r \| md5sum`      | 0.1–0.2 | 0.64      | 0.65–0.66   | 0.52           |
| a shell loop of 100,000 steps          | 0.31    | 2.31–2.39 | 2.33        | 2.25           |
| Python: JSON of 2,000 lists            | 0.2–0.3 | 2.31–2.52 | 1.90–1.92   | 1.82–2.03      |

The commands, as run:

```sh
head -c 20000000 /dev/urandom > /tmp/blob && sync          # (before the others)
sha256sum /tmp/blob
perl -e '$s=0; $s+=$_ for 1..3000000; print "$s\n"'
seq 100000 | sort -r | md5sum
i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done; echo $i
python3 -c 'import json; print(sum(len(json.dumps(list(range(i)))) for i in range(2000)))'
```

Each command starts new processes, so the times include starting them (loading and translating their code), not
only the work.
