# Sill-win

Windows host for the [Sill](https://github.com/Saffsanity/sill) iPhone and iPad client.

Independent project, not affiliated with or endorsed by the Sill project.

![Sill-win home screen while sharing](screenshots/home-sharing.png)

| Pair a device | Choose what to share |
| --- | --- |
| ![Pairing screen with a QR code and a typed code](screenshots/home-pairing.png) | ![Sharing settings](screenshots/sharing.png) |

## Build

On Windows 11 x64, with Rust and the Windows SDK (`rc.exe` on `PATH`):

```powershell
cargo build --release --locked --manifest-path panespan\Cargo.toml -p panespan-host
```

From Linux, with the `x86_64-pc-windows-gnullvm` Rust target and Zig 0.16.0 installed through mise:

```bash
panespan/scripts/cross-windows.sh build --locked
```

## Run

Start `Sill-win.exe` to open the app, or run `Sill-win.exe --help` for the command line.

## License

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
