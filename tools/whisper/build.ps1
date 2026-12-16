# Builds whisper-cli-vk.exe (ซับอัตโนมัติ) and whisper-server-vk.exe (ซับสด: keeps the model loaded): whisper.cpp (MIT) with the Vulkan backend, so any
# graphics card (NVIDIA / AMD / Intel) can transcribe; without one it runs on the processor.
# One file: ggml is linked in and so is the C/C++ runtime, and OpenMP is off (its DLL is part of
# the Visual C++ redistributable, which not every PC has).
# Its only outside need is vulkan-1.dll, which every graphics driver installs.
#
# Needs: Visual Studio Build Tools (C++), CMake, the Vulkan SDK (winget: Kitware.CMake,
# KhronosGroup.VulkanSDK), git.
# Usage: powershell -File tools\whisper\build.ps1 -Work <empty folder>
# Then upload <Work>\whisper-cli-vk.exe to the models-v1 release and pin its size and SHA-256
# in src-tauri/src/subtitle.rs.
param([Parameter(Mandatory)][string]$Work, [string]$Tag = "v1.9.6")
$ErrorActionPreference = "Stop"
if (-not $env:VULKAN_SDK) { $env:VULKAN_SDK = (Get-ChildItem C:\VulkanSDK -Directory | Sort-Object Name | Select-Object -Last 1).FullName }
$env:Path = "C:\Program Files\CMake\bin;$env:VULKAN_SDK\Bin;$env:Path"
New-Item -ItemType Directory -Force $Work | Out-Null
$src = Join-Path $Work "whisper.cpp"
if (-not (Test-Path $src)) { git clone -q --depth 1 --branch $Tag https://github.com/ggml-org/whisper.cpp $src }
$b = Join-Path $Work "build"
cmake -S $src -B $b -DGGML_VULKAN=ON -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF -DWHISPER_BUILD_TESTS=OFF -DGGML_OPENMP=OFF `
  -DCMAKE_POLICY_DEFAULT_CMP0091=NEW -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded
if ($LASTEXITCODE) { throw "cmake configure failed" }
cmake --build $b --config Release -j 8 --target whisper-cli whisper-server
if ($LASTEXITCODE) { throw "build failed" }
foreach ($n in "cli", "server") {
  $out = Join-Path $Work "whisper-$n-vk.exe"
  Copy-Item (Join-Path $b "bin\Release\whisper-$n.exe") $out -Force
  Get-FileHash $out -Algorithm SHA256 | Format-List Hash, Path
  (Get-Item $out).Length
}
