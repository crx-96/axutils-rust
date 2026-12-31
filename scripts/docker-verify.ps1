#!/usr/bin/env pwsh
<#
.SYNOPSIS
    在 Docker 隔离容器中运行 axutils 的测试、检查、矩阵与自定义 cargo 命令。

.DESCRIPTION
    通过统一 Linux 验证镜像补齐 cmake、nasm、clang、perl、rustfmt、clippy 等工具，
    默认以只读方式挂载仓库并复用独立的 Docker 命名缓存卷，避免因本机环境差异导致的编译或测试失败。

.EXAMPLE
    .\scripts\docker-verify.ps1 quick
    .\scripts\docker-verify.ps1 test
    .\scripts\docker-verify.ps1 -Toolchain msrv test
    .\scripts\docker-verify.ps1 matrix scheduler_abort_runtime_contract
    .\scripts\docker-verify.ps1 docs-examples
    .\scripts\docker-verify.ps1 cargo test -p axutils-http --all-features
#>

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$DockerfilePath = Join-Path $RepoRoot "docker\verify.Dockerfile"
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"

function Show-Usage {
    @"
用法:
  .\scripts\docker-verify.ps1 [选项] <命令> [参数...]

前置选项:
  -Toolchain <stable|msrv>   选择工具链 (默认: stable；msrv 自动读取 Cargo.toml 的 rust-version)
  -RustImage <image>         显式指定基础 Rust 镜像 (例如 rust:1.100.0-bookworm)
  -Rebuild                   强制重新构建验证镜像
  -Isolated                  不复用 work 缓存卷，使用一次性容器临时目录进行纯净验证
  -Jobs <N>                  设置容器内 CARGO_BUILD_JOBS (默认: 4，或 AXUTILS_DOCKER_JOBS)
  -Cpus <N>                  设置 docker run CPU 上限 (默认: 4，或 AXUTILS_DOCKER_CPUS)
  -Memory <SIZE>             设置 docker run 内存上限 (默认: 6g，或 AXUTILS_DOCKER_MEMORY)
  -TestThreads <N>           设置测试线程数 (默认: 2，或 AXUTILS_TEST_THREADS)
  -NoAutoStart               Docker 守护进程未运行时不自动尝试启动 Docker Desktop
  -Help | -h                 显示帮助

常用命令:
  env                        查看容器内工具链与原生工具版本
  quick                      快速检查 (fmt / xtask check-deps / check / test / clippy / tree / git diff --check)
  fmt                        格式检查 (cargo fmt --all -- --check)
  fmt-fix                    使用容器 rustfmt 原地格式化宿主机源码
  clippy                     无默认与全部 feature 的全工作区 Clippy 检查
  quality                    对齐 CI Format, Dep Graph and Clippy
  test                       对齐 CI Tests (全工作区无默认与全部 feature)
  test-msrv                  快捷方式：以 MSRV 工具链运行 test
  nextest [ARGS...]          使用 cargo-nextest 运行全工作区单元/集成测试 (不含 doctests)
  coverage                   使用 cargo-llvm-cov 采集全工作区覆盖率基线与 LCOV 报告
  bench [ARGS...]            运行 criterion 基准 (默认 --all-features)
  policy [--offline]         运行 cargo-deny 与 cargo-semver-checks (默认最新 v* 标签，支持 --baseline-rev <rev> 或 AXUTILS_SEMVER_BASELINE_REV)
  matrix [CASE_FILTER]       运行 xtask check-deps、正交 feature 回归与 downstream_contracts
  docs-examples [--dir PATH] 运行 cargo xtask check-docs 隔离编译 Markdown 示例
  docs                       对齐 CI Documentation (全工作区 rustdoc + xtask check-docs)
  rustdoc-lint               规范审查补充检查 (全工作区 missing_docs + Rustdoc 测试)
  package                    发布前全工作区打包核验与 publish --workspace --dry-run
  ci | all                   完整非 live CI 验证 (quality + test + matrix + docs + package)
  cargo <ARGS...>            透传执行任意 cargo 命令 (如领域验证)
  shell                      进入容器交互式 bash
  build-image                仅构建验证镜像
  clean-cache                清理本脚本创建的 axutils-verify-* Docker 缓存卷

提示:
  在 PowerShell 中调用 "cargo test ... -- --ignored" 时，为避免 pwsh 吃掉第一个 "--"，
  可将 "--" 写作 "'--'"，或直接使用内置子命令 (如 matrix / docs-examples)。
"@
}

function Get-MsrvVersion {
    $content = Get-Content -Path $CargoTomlPath -Raw
    if ($content -match '(?m)^\s*rust-version\s*=\s*"([^"]+)"') {
        $ver = $Matches[1].Trim()
        if (($ver -split '\.').Count -eq 2) {
            return "$ver.0"
        }
        return $ver
    }
    throw "无法从 $CargoTomlPath 解析 workspace.package.rust-version"
}

function Ensure-DockerReady {
    param([bool]$AutoStart)

    $dockerCmd = Get-Command docker -ErrorAction SilentlyContinue
    if (-not $dockerCmd) {
        throw "未检测到 docker CLI，请先安装 Docker Desktop 或 Docker Engine。"
    }

    $null = & docker info --format '{{.ServerVersion}}' 2>$null
    if ($LASTEXITCODE -eq 0) {
        return
    }

    if (-not $AutoStart) {
        throw "Docker 守护进程未运行，请先启动 Docker Desktop 后重试。"
    }

    $candidates = @(
        (Join-Path $env:ProgramFiles "Docker\Docker\Docker Desktop.exe"),
        (Join-Path $env:LOCALAPPDATA "Docker\Docker Desktop.exe")
    )
    $desktopExe = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $desktopExe) {
        throw "Docker 守护进程未运行，且未在默认路径找到 Docker Desktop.exe，请手动启动 Docker 后重试。"
    }

    Write-Host "==> 检测到 Docker 未运行，正在启动 Docker Desktop..."
    Start-Process -FilePath $desktopExe | Out-Null

    $maxAttempts = 30
    for ($i = 1; $i -le $maxAttempts; $i++) {
        Start-Sleep -Seconds 2
        $ver = & docker info --format '{{.ServerVersion}}' 2>$null
        if ($LASTEXITCODE -eq 0 -and $ver) {
            Write-Host "==> Docker 守护进程已就绪 (Server $ver)"
            return
        }
    }

    throw "等待 Docker Desktop 就绪超时（60 秒），请确认 Docker Desktop 启动完成后重试。"
}

function Resolve-BaseRustImage {
    param(
        [string]$Toolchain,
        [string]$ExplicitImage
    )

    if ($ExplicitImage) {
        return $ExplicitImage
    }
    if ($env:AXUTILS_DOCKER_RUST_IMAGE) {
        return $env:AXUTILS_DOCKER_RUST_IMAGE
    }

    if ($Toolchain -eq "msrv") {
        $msrv = Get-MsrvVersion
        return "rust:${msrv}-bookworm"
    }

    # stable 模式优先复用本机已缓存的 rust:bookworm 或与本机 rustc 同版本的 bookworm 镜像，减少大镜像重复拉取。
    $null = & docker image inspect "rust:bookworm" 2>$null
    if ($LASTEXITCODE -eq 0) {
        return "rust:bookworm"
    }

    $rustcCmd = Get-Command rustc -ErrorAction SilentlyContinue
    if ($rustcCmd) {
        $rustcOut = & rustc --version 2>$null
        if ($rustcOut -match 'rustc\s+(\d+\.\d+\.\d+)') {
            $candidate = "rust:$($Matches[1])-bookworm"
            $null = & docker image inspect $candidate 2>$null
            if ($LASTEXITCODE -eq 0) {
                return $candidate
            }
        }
    }

    return "rust:bookworm"
}

function Ensure-Volume {
    param([string]$VolumeName)

    $null = & docker volume inspect $VolumeName 2>$null
    if ($LASTEXITCODE -ne 0) {
        & docker volume create --label managed-by=axutils-docker-verify $VolumeName | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "创建 Docker 缓存卷失败: $VolumeName"
        }
    }
}

function Ensure-VerifyImage {
    param(
        [string]$ImageTag,
        [string]$BaseImage,
        [bool]$ForceRebuild
    )

    if (-not $ForceRebuild) {
        $null = & docker image inspect $ImageTag 2>$null
        if ($LASTEXITCODE -eq 0) {
            return
        }
    }

    Write-Host "==> 构建验证镜像 $ImageTag (基础镜像: $BaseImage)"
    $buildArgs = @(
        "build",
        "-f", $DockerfilePath,
        "-t", $ImageTag,
        "--build-arg", "RUST_IMAGE=$BaseImage",
        $RepoRoot
    )

    & docker @buildArgs
    if ($LASTEXITCODE -ne 0) {
        throw "构建 Docker 验证镜像失败 (exit $LASTEXITCODE)"
    }
}

# 手动解析前置选项，保证子命令（尤其是 cargo）后的参数完整透传不被 PowerShell 拦截。
$Toolchain = "stable"
$RustImage = ""
$Rebuild = $false
$Isolated = $false
$BuildJobs = if ($env:AXUTILS_DOCKER_JOBS) { $env:AXUTILS_DOCKER_JOBS } else { "4" }
$DockerCpus = if ($env:AXUTILS_DOCKER_CPUS) { $env:AXUTILS_DOCKER_CPUS } else { "4" }
$DockerMemory = if ($env:AXUTILS_DOCKER_MEMORY) { $env:AXUTILS_DOCKER_MEMORY } else { "6g" }
$TestThreads = if ($env:AXUTILS_TEST_THREADS) { $env:AXUTILS_TEST_THREADS } else { "2" }
$DevCodegenUnits = if ($env:CARGO_PROFILE_DEV_CODEGEN_UNITS) { $env:CARGO_PROFILE_DEV_CODEGEN_UNITS } else { "32" }
$TestCodegenUnits = if ($env:CARGO_PROFILE_TEST_CODEGEN_UNITS) { $env:CARGO_PROFILE_TEST_CODEGEN_UNITS } else { "32" }
$AutoStart = $true

$remaining = @()
$idx = 0
while ($idx -lt $args.Count) {
    $token = [string]$args[$idx]
    switch -Regex ($token) {
        '^(?i)(?:-Help|--help|-h)$' {
            Show-Usage
            exit 0
        }
        '^(?i)(?:-Toolchain|--toolchain)$' {
            if ($idx + 1 -ge $args.Count) { throw "选项 $token 缺少参数值" }
            $Toolchain = [string]$args[$idx + 1]
            $idx += 2
            continue
        }
        '^(?i)(?:-RustImage|--rust-image)$' {
            if ($idx + 1 -ge $args.Count) { throw "选项 $token 缺少参数值" }
            $RustImage = [string]$args[$idx + 1]
            $idx += 2
            continue
        }
        '^(?i)(?:-Rebuild|--rebuild)$' {
            $Rebuild = $true
            $idx += 1
            continue
        }
        '^(?i)(?:-Isolated|--isolated)$' {
            $Isolated = $true
            $idx += 1
            continue
        }
        '^(?i)(?:-Jobs|--jobs)$' {
            if ($idx + 1 -ge $args.Count) { throw "选项 $token 缺少参数值" }
            $BuildJobs = [string]$args[$idx + 1]
            $idx += 2
            continue
        }
        '^(?i)(?:-Cpus|--cpus)$' {
            if ($idx + 1 -ge $args.Count) { throw "选项 $token 缺少参数值" }
            $DockerCpus = [string]$args[$idx + 1]
            $idx += 2
            continue
        }
        '^(?i)(?:-Memory|--memory)$' {
            if ($idx + 1 -ge $args.Count) { throw "选项 $token 缺少参数值" }
            $DockerMemory = [string]$args[$idx + 1]
            $idx += 2
            continue
        }
        '^(?i)(?:-TestThreads|--test-threads)$' {
            if ($idx + 1 -ge $args.Count) { throw "选项 $token 缺少参数值" }
            $TestThreads = [string]$args[$idx + 1]
            $idx += 2
            continue
        }
        '^(?i)(?:-NoAutoStart|--no-auto-start)$' {
            $AutoStart = $false
            $idx += 1
            continue
        }
        default {
            $remaining = @($args[$idx..($args.Count - 1)])
            break
        }
    }
    if (@($remaining).Count -gt 0) {
        break
    }
}

if (@($remaining).Count -eq 0) {
    Show-Usage
    exit 0
}

$Command = [string]$remaining[0]
$SubArgs = @()
if (@($remaining).Count -gt 1) {
    $SubArgs = @($remaining[1..($remaining.Count - 1)])
}

if ($Command -eq "help") {
    Show-Usage
    exit 0
}

if ($Command -eq "test-msrv") {
    $Toolchain = "msrv"
    $Command = "test"
}

if ($Toolchain -notin @("stable", "msrv")) {
    throw "不支持的 Toolchain: $Toolchain（仅支持 stable 或 msrv）"
}

Ensure-DockerReady -AutoStart $AutoStart

if ($Command -eq "clean-cache") {
    Write-Host "==> 清理 axutils-verify-* Docker 缓存卷..."
    $volumes = @(& docker volume ls -q --filter "label=managed-by=axutils-docker-verify" | Where-Object { $_ })
    if ($volumes.Count -gt 0) {
        foreach ($vol in $volumes) {
            Write-Host "移除缓存卷: $vol"
            & docker volume rm $vol
        }
    } else {
        Write-Host "未找到由本脚本创建的缓存卷。"
    }
    exit 0
}

$BaseImage = Resolve-BaseRustImage -Toolchain $Toolchain -ExplicitImage $RustImage
$TagKey = if ($Toolchain -eq "msrv") {
    "msrv-$(Get-MsrvVersion)"
} else {
    ($BaseImage -replace '[^a-zA-Z0-9._-]', '-')
}
$ImageTag = "axutils-verify:$TagKey"

Ensure-VerifyImage -ImageTag $ImageTag -BaseImage $BaseImage -ForceRebuild $Rebuild

if ($Command -eq "build-image") {
    Write-Host "==> 镜像已就绪: $ImageTag"
    exit 0
}

$CargoVolume = "axutils-verify-cargo"
$TargetVolume = "axutils-verify-target-$TagKey"
$WorkVolume = "axutils-verify-work-$TagKey"

Ensure-Volume -VolumeName $CargoVolume
Ensure-Volume -VolumeName $TargetVolume
if (-not $Isolated) {
    Ensure-Volume -VolumeName $WorkVolume
}

$mountMode = if ($Command -eq "fmt-fix") { "rw" } else { "ro" }

$runArgs = @(
    "run", "--rm",
    "--cpus=$DockerCpus",
    "--memory=$DockerMemory",
    "--label", "managed-by=axutils-docker-verify",
    "-v", "${RepoRoot}:/src:${mountMode}",
    "-v", "${CargoVolume}:/cache/cargo",
    "-v", "${TargetVolume}:/cache/target",
    "-e", "AXUTILS_TEST_THREADS=$TestThreads",
    "-e", "RUST_TEST_THREADS=$TestThreads",
    "-e", "NEXTEST_TEST_THREADS=$TestThreads",
    "-e", "CARGO_PROFILE_DEV_CODEGEN_UNITS=$DevCodegenUnits",
    "-e", "CARGO_PROFILE_TEST_CODEGEN_UNITS=$TestCodegenUnits"
)

if ($Isolated) {
    $runArgs += @("-e", "AXUTILS_WORK_DIR=/tmp/axutils-work")
} else {
    $runArgs += @("-v", "${WorkVolume}:/work")
}

if ($BuildJobs) {
    $runArgs += @("-e", "CARGO_BUILD_JOBS=$BuildJobs")
}
if ($env:AXUTILS_OFFLINE) {
    $runArgs += @("-e", "AXUTILS_OFFLINE=$($env:AXUTILS_OFFLINE)")
}
if ($env:AXUTILS_SEMVER_BASELINE_REV) {
    $runArgs += @("-e", "AXUTILS_SEMVER_BASELINE_REV=$($env:AXUTILS_SEMVER_BASELINE_REV)")
}

if ($Command -eq "shell") {
    $runArgs += @("-it")
}

$runArgs += @($ImageTag, $Command)
if (@($SubArgs).Count -gt 0) {
    $runArgs += $SubArgs
}

& docker @runArgs
exit $LASTEXITCODE
