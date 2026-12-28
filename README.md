# Minecraft Modrinth Box

A Rust CLI for installing and launching isolated Modrinth `.mrpack` instances.

## Requirements

- Rust and Cargo to build; Windows also needs the Visual C++ build tools.
- Java on `PATH`, suitable for the pack's Minecraft version. Minecraft 1.21.1
  requires Java 21. Java is not installed automatically.
- Internet access and sufficient disk space for Minecraft, its loader, and mods.
- A Microsoft account that owns Minecraft: Java Edition and a Microsoft
  application client ID authorized for Xbox Live and Minecraft services. An
  ordinary app registration may not have the necessary Minecraft authorization.

## Usage

```powershell
cargo build --release
.\target\release\mmb.exe inspect "<some-pack>.mrpack"
.\target\release\mmb.exe install "<some-pack>.mrpack" "<instance-path>"
.\target\release\mmb.exe launch "<instance-path>" --client-id "YOUR-APPLICATION-ID"
```

`MMB_CLIENT_ID` can be used instead of `--client-id`. Launch prints a Microsoft
device sign-in instruction; follow it in your own browser. Sign-in is required
on each launch; the tool does not save tokens.

The instance contains Minecraft files in `minecraft`, player files in `game`,
and the managed-file record in `mmb-state.json`. The tool installs required
client files and applies `overrides` and `client-overrides`; optional and
server-only files are skipped. Vanilla, Fabric, Quilt, Forge, and NeoForge
dependencies are supported. Downloads are checked against the pack's SHA-512
hash and size.

Re-run `install` with a newer pack to update. Unchanged obsolete managed files
are removed, and unrelated files such as saves are preserved. An update stops
if a managed file was modified locally or a new file would overwrite an
unmanaged file with different contents. Back up or restore such files first.
Updates are not transactional if a filesystem error interrupts the final copy;
back up the instance before updating. Keep `mmb-state.json` alongside it.