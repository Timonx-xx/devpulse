# 安装 miaomo-bot：从 GitHub 最新正式版下载，校验 SHA-256 后放入用户目录，不需要管理员权限。
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$version = if ($env:MIAOMO_BOT_VERSION) { $env:MIAOMO_BOT_VERSION } else { 'latest' }
$dest = if ($env:MIAOMO_BOT_INSTALL_DIR) { $env:MIAOMO_BOT_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'miaomo-bot' }
$asset = 'miaomo-bot-windows-x86_64.exe'
$repo = 'https://github.com/Timonx-xx/miaomo/releases'
$base = if ($version -eq 'latest') { "$repo/latest/download" } else { "$repo/download/$version" }
$tmp = Join-Path ([IO.Path]::GetTempPath()) ([Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    Invoke-WebRequest -UseBasicParsing "$base/$asset" -OutFile "$tmp\$asset"
    Invoke-WebRequest -UseBasicParsing "$base/$asset.sha256" -OutFile "$tmp\$asset.sha256"
    $want = ((Get-Content "$tmp\$asset.sha256" -TotalCount 1) -split '\s+')[0]
    $got = (Get-FileHash "$tmp\$asset" -Algorithm SHA256).Hash
    if (-not $want -or $want -ne $got) { throw 'SHA-256 校验不一致' }
    New-Item -ItemType Directory -Force -Path $dest | Out-Null
    Move-Item -Force "$tmp\$asset" (Join-Path $dest 'miaomo-bot.exe')
    $user = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($user -split ';') -notcontains $dest) { [Environment]::SetEnvironmentVariable('Path', (@($dest, $user) | Where-Object { $_ }) -join ';', 'User') }
    if (($env:Path -split ';') -notcontains $dest) { $env:Path = "$dest;$env:Path" }
    Write-Host "已安装 $dest\miaomo-bot.exe"
} finally { Remove-Item -Recurse -Force $tmp }
