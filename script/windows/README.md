# Inno Setup installer script

## What is `windows-installer.iss`?

On Windows, programs are conventionally installed using an installer, also known as an installation wizard.
The installer is a single executable that takes care of:
* Creating a directory to store the program's files
* Downloading assets
* Initializing registry entries
* Creating a desktop icon
* ... and more, depending on the application's needs.


`windows-installer.iss` is an **Inno Setup script**:
a configuration file for building the Uncaged installer.
The Inno Setup Compiler takes a script file and generates an installer executable.
This is roughly equivalent to the bundling process on MacOS.


## How to edit the installer

See the Inno Setup documentation: [Inno Setup Help](https://jrsoftware.org/ishelp/).
This script can be edited manually using any code editor.
However, it requires the Inno Setup compiler to be turned into a `.exe` file.


## How to compile this installer

Use `bundle.ps1`. It builds the app, prepares its resources, and runs the Inno Setup compiler
with the right values, so don't run `ISCC` on the script yourself.

In PowerShell, from the root of the repository:

1. Set up your machine with `.\script\windows\bootstrap.ps1`. It also installs Inno Setup.
   `ISCC.exe` has to be on your `PATH`. By default it is in `C:\Program Files (x86)\Inno Setup 6`.
2. Install `cargo-about`, which lists the licenses:

   ```powershell
   cargo install --locked cargo-about@0.8.4
   ```
3. To build for ARM on an x64 machine, also add the ARM64 C++ build tools in the Visual Studio
   Installer, and the Rust target:

   ```powershell
   rustup target add aarch64-pc-windows-msvc
   ```
4. Build the installer. Use `-ARCH arm64` for ARM:

   ```powershell
   .\script\windows\bundle.ps1 -CHANNEL oss -ARCH x64 -RELEASE_TAG vX.Y.Z
   ```

The installer is `script\windows\Output\UncagedSetup.exe`, or `UncagedSetup-arm64.exe` for ARM.


## Using icons

Windows has its own icon file format that bundles together multiple icon sizes.
App icons are located in `app/channels/<channel_name>/icon/no-padding`.
The `.ico` files are generated using imagemagick:

```shell
convert 16x16.png 32x32.png 48x48.png 64x64.png 256x256.png icon.ico
```

Note that sizes above 256x256 are not supported.
See the [Inno Setup docs](https://jrsoftware.org/ishelp/index.php?topic=setup_setupiconfile).
