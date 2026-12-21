# Optional WDM Kernel Streaming output

WASAPI exclusive is the Windows default. Kernel Streaming is available to the Rust engine and the native client when started with `ADAM_WINDOWS_OUTPUT=ks`. It opens WDM-KS render pins through PortAudio. The strict patch allows a 24-bit sample to use a 32-bit WaveRT container with 24 valid bits and rejects channel expansion or a lower sample resolution. The callback uses an 80 ms PCM ring and disables software clipping and dithering in PortAudio.

## Build the DLL on Windows

From this directory, with Git, CMake and a Windows C/C++ toolchain installed:

```powershell
$patch = (Resolve-Path .\strict-wdm-ks.patch).Path
git clone --branch v19.7.0 --depth 1 https://github.com/PortAudio/portaudio.git portaudio-src
git -C portaudio-src apply --unidiff-zero $patch
cmake -S portaudio-src -B portaudio-build -A x64 -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DPA_USE_WDMKS=ON -DPA_USE_WASAPI=OFF -DPA_USE_WMME=OFF -DPA_USE_DS=OFF -DPA_USE_ASIO=OFF -DPA_BUILD_SHARED=ON -DPA_BUILD_STATIC=OFF
cmake --build portaudio-build --config Release
```

Use a DLL matching the architecture of the Adam executable. Set the path to the resulting DLL before launching Adam:

```powershell
$env:ADAM_WINDOWS_OUTPUT = 'ks'
$env:ADAM_KS_PORTAUDIO = 'C:\path\to\portaudio.dll'
```

To select a device other than the WDM-KS default, set `ADAM_KS_DEVICE` to its PortAudio device index. PortAudio's `pa_devs` example can enumerate the indices when built from the same source and configuration with `PA_BUILD_EXAMPLES=ON`. Unset `ADAM_WINDOWS_OUTPUT` or set it to `wasapi` to use WASAPI exclusive.

The DLL must include the strict patch. Ordinary PortAudio builds can retry with a different sample resolution and reject Adam's strict-mode flag. The backend reports driver refusal without trying a weaker KS format. The existing Electron direct-output fallback still applies when the Rust engine cannot start direct playback.

KS playback position estimates device latency from PortAudio's stream information. Hardware validation requires a Windows driver exposing a WDM-KS render pin, and bit-perfect validation requires comparing captured digital output with the source PCM.
