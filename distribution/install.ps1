# Windows 安装入口，支持 Windows PowerShell 5.1 与 PowerShell 7。
param(
    [string]$Version,
    [ValidateSet('stable', 'beta', 'rc')]
    [string]$Channel = 'stable',
    [string]$InstallDir = $(if ($env:MOC_INSTALL_DIR) { $env:MOC_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'moc\bin' })
)
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$repo = 'https://github.com/juzi5201314/moc'
$architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
switch ($architecture) {
    'X64' { $platform = 'windows-x86_64-msvc' }
    'Arm64' { $platform = 'windows-aarch64-msvc' }
    default { throw "暂不支持 Windows/$architecture" }
}
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
$InstallDir = (Resolve-Path -LiteralPath $InstallDir).Path
$destination = Join-Path $InstallDir 'moc.exe'

function Add-MocPath {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (@($userPath -split ';') -notcontains $InstallDir) {
        [Environment]::SetEnvironmentVariable('Path', "$InstallDir;$userPath", 'User')
    }
    if (@($env:Path -split ';') -notcontains $InstallDir) {
        $env:Path = "$InstallDir;$env:Path"
    }
}

function Get-MocVersion([string]$Tag) {
    $match = [regex]::Match($Tag, '^v(?<major>0|[1-9][0-9]*)\.(?<minor>0|[1-9][0-9]*)\.(?<patch>0|[1-9][0-9]*)(?:-(?<pre>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$')
    if (!$match) { return $null }
    $prerelease = $match.Groups['pre'].Value
    if ($prerelease) {
        foreach ($identifier in $prerelease.Split('.')) {
            if ($identifier -match '^0[0-9]+$') { return $null }
        }
    }
    try {
        return [pscustomobject]@{
            Major = [UInt64]::Parse($match.Groups['major'].Value)
            Minor = [UInt64]::Parse($match.Groups['minor'].Value)
            Patch = [UInt64]::Parse($match.Groups['patch'].Value)
            Prerelease = $prerelease
        }
    } catch {
        return $null
    }
}

function Compare-MocVersion($Left, $Right) {
    foreach ($part in @('Major', 'Minor', 'Patch')) {
        if ($Left.$part -gt $Right.$part) { return 1 }
        if ($Left.$part -lt $Right.$part) { return -1 }
    }
    if (!$Left.Prerelease -and $Right.Prerelease) { return 1 }
    if ($Left.Prerelease -and !$Right.Prerelease) { return -1 }
    if (!$Left.Prerelease) { return 0 }
    $leftParts = $Left.Prerelease.Split('.')
    $rightParts = $Right.Prerelease.Split('.')
    for ($index = 0; $index -lt [Math]::Min($leftParts.Length, $rightParts.Length); $index++) {
        $leftNumeric = $leftParts[$index] -match '^[0-9]+$'
        $rightNumeric = $rightParts[$index] -match '^[0-9]+$'
        if ($leftNumeric -and $rightNumeric) {
            $leftNumber = [System.Numerics.BigInteger]::Parse($leftParts[$index])
            $rightNumber = [System.Numerics.BigInteger]::Parse($rightParts[$index])
            if ($leftNumber -gt $rightNumber) { return 1 }
            if ($leftNumber -lt $rightNumber) { return -1 }
        } elseif ($leftNumeric) {
            return -1
        } elseif ($rightNumeric) {
            return 1
        } else {
            $comparison = [string]::CompareOrdinal($leftParts[$index], $rightParts[$index])
            if ($comparison -gt 0) { return 1 }
            if ($comparison -lt 0) { return -1 }
        }
    }
    return [Math]::Sign($leftParts.Length - $rightParts.Length)
}

if ($Version -and $Channel -ne 'stable') {
    throw '-Version 不能与 -Channel beta / rc 同时使用'
}
# 仅回收一天前中断的安装。跳过重解析点、活跃进程以及目标程序缺失时的回滚副本。
$cutoff = [DateTime]::UtcNow.AddDays(-1)
foreach ($item in Get-ChildItem -LiteralPath $InstallDir -Force -ErrorAction SilentlyContinue) {
    if ($item.LastWriteTimeUtc -ge $cutoff -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
    if ($item.PSIsContainer -and $item.Name -cmatch '^\.moc-install-(?:([1-9][0-9]{0,9})-)?[a-f0-9]{32}$') {
        if ($Matches[1] -and (Get-Process -Id $Matches[1] -ErrorAction SilentlyContinue)) { continue }
        try {
            $parts = @(Get-ChildItem -LiteralPath $item.FullName -Force)
            if ($parts | Where-Object { $_.PSIsContainer -or ($_.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $_.Name -cnotin @('moc.exe', 'checksum') }) { continue }
            foreach ($part in $parts) { [IO.File]::Delete($part.FullName) }
            [IO.Directory]::Delete($item.FullName)
        } catch { continue }
    } elseif (!$item.PSIsContainer -and $item.Name -cmatch '^moc\.exe\.old-[a-f0-9]{32}$') {
        $installed = Get-Item -LiteralPath $destination -ErrorAction SilentlyContinue
        if ($installed -and !$installed.PSIsContainer -and !($installed.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            Remove-Item -LiteralPath $item.FullName -Force -ErrorAction SilentlyContinue
        }
    }
}
if (!$Version -and $Channel -eq 'stable' -and (Test-Path -LiteralPath $destination -PathType Leaf)) {
    & $destination update
    if ($LASTEXITCODE -ne 0) { throw "moc update 失败：$LASTEXITCODE" }
    Add-MocPath
    return
}
if (!$Version) {
    $releaseRecords = [System.Collections.Generic.List[object]]::new()
    $stableExists = $false
    for ($page = 1; ; $page++) {
        # Invoke-RestMethod 将整页 JSON 数组作为一个对象返回，再套 @() 会把整页当成一条发布记录。
        $pageReleases = Invoke-RestMethod -Uri "https://api.github.com/repos/juzi5201314/moc/releases?per_page=100&page=$page" -Headers @{ 'User-Agent' = 'moc-installer'; 'Accept' = 'application/vnd.github+json' }
        foreach ($release in $pageReleases) {
            if ($release.draft) { continue }
            $parsedVersion = Get-MocVersion $release.tag_name
            if (!$parsedVersion) { continue }
            if (!$parsedVersion.Prerelease) { $stableExists = $true }
            $releaseRecords.Add([pscustomobject]@{ Release = $release; Version = $parsedVersion })
        }
        if ($pageReleases.Count -lt 100) { break }
    }

    $selectedChannel = $Channel
    if ($selectedChannel -eq 'stable' -and !$stableExists) {
        $selectedChannel = 'beta'
        Write-Host '尚无稳定版，自动安装最新 beta'
    }

    $bestTag = $null
    $bestVersion = $null
    foreach ($record in $releaseRecords) {
        $prerelease = $record.Version.Prerelease
        if ($selectedChannel -eq 'stable') {
            if ($prerelease) { continue }
        } elseif (!$prerelease -or (@($prerelease.Split('.')) -cnotcontains $selectedChannel)) {
            continue
        }

        $tag = $record.Release.tag_name
        $asset = "moc-$tag-$platform.exe"
        $assetNames = @($record.Release.assets | ForEach-Object { $_.name })
        if ($assetNames -cnotcontains $asset -or $assetNames -cnotcontains "${asset}.sha256") { continue }
        if (!$bestVersion -or (Compare-MocVersion $record.Version $bestVersion) -gt 0) {
            $bestTag = $tag
            $bestVersion = $record.Version
        }
    }
    if (!$bestTag) { throw "没有具备当前平台完整附件的 $selectedChannel 版本" }
    $Version = $bestTag
}
$tag = 'v' + ($Version -creplace '^v', '')
if (!(Get-MocVersion $tag)) { throw "无效版本：$tag" }
$asset = "moc-$tag-$platform.exe"
$temp = Join-Path $InstallDir (".moc-install-$PID-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp | Out-Null
$download = Join-Path $temp 'moc.exe'
$backup = "$destination.old-$([Guid]::NewGuid().ToString('N'))"
try {
    Write-Host "正在下载 $tag（$platform）"
    Invoke-WebRequest -UseBasicParsing -Uri "$repo/releases/download/$tag/$asset" -OutFile $download
    $checksumPath = Join-Path $temp 'checksum'
    Invoke-WebRequest -UseBasicParsing -Uri "$repo/releases/download/$tag/$asset.sha256" -OutFile $checksumPath
    $parts = (Get-Content -LiteralPath $checksumPath -Raw).Trim() -split '\s+'
    if ($parts.Length -ne 2 -or $parts[0] -notmatch '^[0-9a-fA-F]{64}$' -or $parts[1] -cne $asset) {
        throw '校验文件格式错误'
    }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $download).Hash -ne $parts[0]) {
        throw 'SHA-256 校验失败，保留已有安装'
    }
    $actual = & $download --version
    if ($LASTEXITCODE -ne 0 -or $actual -cne "moc $($tag.Substring(1))") {
        throw '下载的程序版本不匹配'
    }
    # Windows 正在运行的程序不能覆盖，但可以重命名；失败时恢复旧路径。
    if (Test-Path -LiteralPath $destination) {
        Move-Item -LiteralPath $destination -Destination $backup
    }
    try {
        Move-Item -LiteralPath $download -Destination $destination
    } catch {
        if (Test-Path -LiteralPath $backup) {
            Move-Item -LiteralPath $backup -Destination $destination
        }
        throw
    }
    Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
    Add-MocPath
    Write-Host "已安装 $tag 到 $destination；新终端会自动使用更新后的 PATH"
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force
}
