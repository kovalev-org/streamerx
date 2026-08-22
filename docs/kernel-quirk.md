# Keeping the front panel alive

**Read this before you write anything to the device.**

The Streamer X wedges its front panel — pads, encoders and mute buttons all stop
responding until a power cycle — if you touch the panel while no process is
polling its vendor HID interrupt-IN endpoint, once any application message has
been sent since boot.

USB audio keeps flowing throughout, so nothing on the host shows the failure. It
is Linux-only. Windows never hits it, because its HID stack keeps the endpoint
polled from enumeration to unplug whether or not the vendor application is
running.

## The cause

Once **any** HELLO has been sent since boot, the device pushes a report on its
vendor interrupt-IN endpoint on every physical panel event.

Linux `usbhid` polls that endpoint **only while some process holds the hidraw
node open** — it kills the URB on the last `close()`. Touch the panel with
nothing open and the report has no URB to land in, never reaches the bus, and the
device's control task blocks waiting for a delivery that will not happen.

The predictor is **whether the endpoint was being polled at the instant of the
panel event**, and nothing else:

    handle open at the press?   no   no   no  | yes   yes   yes   yes
    messages sent since boot    1    3    10  |  1     2     5     5
    panel after the press       DEAD DEAD DEAD| OK    OK    OK    OK

It is **not** a message budget. One message with nothing polling wedges on the
next touch; five messages with a handle held survive, on the same boot — and
closing that handle then wedges it on the next press.

## The fix

`HID_QUIRK_ALWAYS_POLL` (`0x400`) tells `usbhid` to keep the interrupt-IN URB
submitted from device-probe to unplug, whether or not anything has the node open
— exactly what Windows does.

The driver that reads this quirk **already ships in every Linux kernel.** Turning
it on for one device is **not a recompile.** Three ways to apply it:

### A. Kernel command line — when `usbhid` is built in

`CONFIG_USB_HID=y` means there is no module to reload, so the parameter goes on
the kernel command line and is read once at boot. With GRUB, add to
`GRUB_CMDLINE_LINUX_DEFAULT` in `/etc/default/grub` and run `grub-mkconfig`.
With systemd-boot, add it to the entry's `options` line. With Limine:

    # /etc/default/limine  — the += concatenates onto the default cmdline
    KERNEL_CMDLINE[default]+=" usbhid.quirks=0x19f7:0x0038:0x400"

    sudo limine-update
    reboot

### B. modprobe.d — when `usbhid` is a loadable module

Check with `lsmod | grep usbhid`. If it is a module, this needs **no reboot**:

    # /etc/modprobe.d/usbhid-rode.conf
    options usbhid quirks=0x19f7:0x0038:0x400

    sudo modprobe -r usbhid && sudo modprobe usbhid

A drop-in example file is in [`packaging/`](../packaging/).

### C. The kernel patch — permanent, and the upstream path

[`kernel/0001-HID-quirks-add-ALWAYS_POLL-for-RODE-Streamer-X.patch`](../kernel/)
adds the device to the kernel's built-in quirk table, so **no boot parameter is
needed at all**. Two lines, against `drivers/hid/hid-ids.h` and
`drivers/hid/hid-quirks.c`, applying cleanly with `git am` on current mainline.

Apply it to a custom kernel build — or, the real goal, get it merged, after which
every future Linux kernel handles the device out of the box with no user action.

### Verifying

    cat /proc/cmdline | grep -o 'usbhid.quirks=[^ ]*'    # method A
    cat /sys/module/usbhid/parameters/quirks             # A or B

## When you do not need it

The quirk is unnecessary while **any** process holds the node open, because
`usbhid` refcounts opens.

- A **program built on this library** holds one `Streamer` session for its whole
  life and is panel-safe by construction.
- `streamerx watch` holds one for as long as it runs.

What is *not* safe without the quirk is a bare one-shot command — `streamerx set`
and friends open, act and close. The CLI checks for both conditions and warns
only when neither applies.

There is deliberately **no daemon**. The quirk does the job in the kernel, and an
application already holds its own session.

## If it has already wedged

Power-cycle the device. Nothing on the host recovers it.

Once wedged, reads fail: `device did not send its state tree`, and a raw HELLO
returns a single 256-byte report instead of the full tree. **Treat the first such
failure as the wedge, not a blip.**

The reverse does not hold. A read that *succeeds* only says the device answered a
moment ago — it is not evidence the panel is alive, and it never applies to a
later moment. Only a person looking at the panel can confirm the panel.

One carve-out: during a **deliberate** reboot — `streamerx reset --yes`, or a
power cycle — that same failed read is the expected observation and means
nothing. The device is off the bus for about 15 seconds and answering again about
20–25 seconds after the write.
