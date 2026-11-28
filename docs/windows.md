# Windows x64

Use Windows 10/11 x64, Git, Node.js 22.12 or later, and Rust installed with rustup. In Visual Studio Build Tools, install **Desktop development with C++** and a Windows SDK.

## Build and run

```powershell
git clone https://github.com/JinXingJX/daily.git
cd daily
rustup toolchain install 1.98.1 --profile minimal
npm run dev
```

The script uses Rust 1.98.1 and builds both GPUI and the sidecar. After the first dependency download, Cargo reuses its build cache. Pass a folder to open it directly.

```powershell
npm run dev -- "C:\Work\My Project"
```

Open **Plugins** in Daily to use the built-in Writer, Trading Timeline, Journal and Short Drama workbenches. Installable extensions use the [native Wasm SDK](../packages/native-plugin-sdk).

## Create an installer

Install NSIS and make `makensis.exe` available on PATH or under the standard NSIS installation directory. Then run:

```powershell
npm run package:win
```

The unsigned x64 installer is written to `release/gpui/`. CI builds it, performs a silent installation, and exercises the installed sidecar protocol. The GPUI window workflow still needs Windows desktop verification.
