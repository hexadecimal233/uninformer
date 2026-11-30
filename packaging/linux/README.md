# Uninformer Linux packaging

Install the system service with `uninformer --install-helper`. From a desktop
session the app re-executes itself through `pkexec`; both PolicyKit actions are
declared in `org.uninformer.helper.policy` and are restricted to
`/usr/bin/uninformer` with the matching `--install-helper` /
`--uninstall-helper` argument. The installer also writes and enables the socket
unit, so the helper is started on first connection.

    install -Dm644 uninformer.sysusers /usr/lib/sysusers.d/uninformer.conf
    systemd-sysusers
    usermod -aG uninformer "$USER"
    install -Dm644 uninformer-helper.service /etc/systemd/system/uninformer-helper.service
    install -Dm644 uninformer-helper.socket /etc/systemd/system/uninformer-helper.socket
    install -Dm644 org.uninformer.helper.policy /usr/share/polkit-1/actions/org.uninformer.helper.policy
    install -Dm644 uninformer.desktop /usr/share/applications/uninformer.desktop
    systemctl daemon-reload
    systemctl enable --now uninformer-helper.socket

`uninformer-helper.socket` owns `/run/uninformer/helper.sock` with
`SocketMode=0660`, `SocketUser=root`, `SocketGroup=uninformer`. The helper
detects systemd's `LISTEN_PID`/`LISTEN_FDS` and accepts the inherited listener;
it only binds the path itself when socket activation is absent (for example a
developer run). If the `uninformer` group is missing, `--install-helper` writes
a 0666 fallback socket and relies on the peer-credential check; packages should
install `uninformer.sysusers` and add the desktop user to the group.

AppImage and Flatpak cannot satisfy the installed-path peer check by default;
they run in limited mode. A distribution package installs the app at the
root-owned `/usr/bin/uninformer`, which is what the helper verifies through
`/proc/<pid>/exe`. Developers can point `UNINFORMER_CLIENT_EXE` at a debug
binary when the helper itself runs non-root.
