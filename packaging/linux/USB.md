# Linux USB / usbmuxd

Lumipane communicates with usbmuxd through `/var/run/usbmuxd`; it does not link
to libimobiledevice or libplist. The distribution's usbmuxd package may depend
on those libraries internally. Wi-Fi does not require a local usbmuxd daemon.

Install the distribution's **usbmuxd** package using the system administrator's
normal process. Lumipane's installer never installs packages, edits `/etc`,
starts services or changes USB permissions.

Most distributions provide a vendor rule such as
`/usr/lib/udev/rules.d/39-usbmuxd.rules` and a systemd service. A service reported
as **static** is normal: udev starts it when a supported Apple device connects;
`systemctl enable usbmuxd` is generally unnecessary. An inactive service with
no phone attached is also normal. Do not create a competing daemon or add a
world-writable USB permission rule.

Inspect the effective vendor rules (including overrides of the same filename
under `/etc/udev/rules.d`), then connect an unlocked phone and accept **Trust**:

```sh
systemctl status usbmuxd.service
systemctl cat usbmuxd.service
grep -R usbmuxd /usr/lib/udev/rules.d /etc/udev/rules.d
journalctl -u usbmuxd.service --since '10 minutes ago'
test -S /var/run/usbmuxd && echo 'usbmuxd socket exists'
```

If the service or activation rules are missing, restore the distribution's
usbmuxd package and rules with the system administrator. Prefer those rules to
a copied custom rule: the device IDs, daemon user (`usbmux` on Arch, sometimes
`usbmuxd` elsewhere), USB configuration handling and executable paths vary.
On non-systemd systems use the distribution's documented usbmuxd service/udev
integration. No additional rule is shipped or automatically installed here.

For independent diagnostics, the optional **libimobiledevice** tools provide
`idevice_id -l` and `idevicepair -u <UDID> validate`. A missing socket, empty
device list or mux failure must be resolved before testing Lumipane over USB.
Do not delete trust records as an initial troubleshooting step.
