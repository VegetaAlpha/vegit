# Installs the newest vegit release on Windows, for the current user (no admin needed).
#
#   irm https://raw.githubusercontent.com/VegetaAlpha/vegit/main/install.ps1 | iex
#
# Downloads the x64 zip from GitHub Releases, checks it against SHA256SUMS.txt, puts
# vegit.exe in %LOCALAPPDATA%\Programs\vegit and adds that folder to the user's PATH.
# Run it again to update. Set $env:VEGIT_VERSION = 'v0.1.2' first to pick a version.

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with the progress bar
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $repo = 'VegetaAlpha/vegit'
    $target = 'x86_64-pc-windows-msvc'
    $dir = Join-Path $env:LOCALAPPDATA 'Programs\vegit'

    if (-not [Environment]::Is64BitOperatingSystem) {
        Write-Host 'vegit needs 64-bit Windows.' -ForegroundColor Red
        return
    }

    $tag = $env:VEGIT_VERSION
    if (-not $tag) {
        $tag = (Invoke-RestMethod "https://api.github.com/repos/$repo/releases/latest" -Headers @{ 'User-Agent' = 'vegit-install' }).tag_name
    }
    $name = "vegit-$tag-$target.zip"
    $base = "https://github.com/$repo/releases/download/$tag"
    Write-Host "Installing vegit $tag ..."

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("vegit-install-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Force $tmp | Out-Null
    try {
        $zip = Join-Path $tmp $name
        Invoke-WebRequest "$base/$name" -OutFile $zip -UseBasicParsing
        $sums = Invoke-WebRequest "$base/SHA256SUMS.txt" -UseBasicParsing
        $text = if ($sums.Content -is [byte[]]) { [Text.Encoding]::UTF8.GetString($sums.Content) } else { $sums.Content }
        $line = $text -split "`n" | Where-Object { $_ -match "\s\*?$([regex]::Escape($name))\s*$" } | Select-Object -First 1
        if (-not $line) { throw "$name is not listed in SHA256SUMS.txt" }
        $want = ($line -split '\s+')[0].ToLower()
        $got = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
        if ($want -ne $got) { throw "checksum mismatch for $name (expected $want, got $got)" }

        Expand-Archive $zip -DestinationPath $tmp -Force
        New-Item -ItemType Directory -Force $dir | Out-Null
        try {
            Copy-Item (Join-Path $tmp 'vegit.exe') (Join-Path $dir 'vegit.exe') -Force
        } catch {
            throw "could not replace $dir\vegit.exe - close every running vegit and try again"
        }
    } finally {
        Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }

    # PATH for new terminals (user scope) and for this one. Read and write the registry
    # directly: entries such as %USERPROFILE%\bin stay as they are (not expanded).
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    try {
        $userPath = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $parts = @($userPath -split ';' | Where-Object { $_ })
        if ($parts -notcontains $dir) {
            $key.SetValue('Path', (($parts + $dir) -join ';'), [Microsoft.Win32.RegistryValueKind]::ExpandString)
            # tell Explorer the environment changed (setting a variable broadcasts it), so new terminals see vegit
            [Environment]::SetEnvironmentVariable('VEGIT_INSTALL', '1', 'User')
            [Environment]::SetEnvironmentVariable('VEGIT_INSTALL', $null, 'User')
            Write-Host "Added $dir to your PATH."
        }
    } finally {
        $key.Close()
    }
    if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }

    Write-Host "vegit $tag is installed in $dir" -ForegroundColor Green

    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        Write-Host 'vegit needs git: install Git for Windows - https://git-scm.com/download/win  (or: winget install Git.Git)' -ForegroundColor Yellow
    }
    if (-not (Test-Path (Join-Path $env:SystemRoot 'System32\vcruntime140.dll'))) {
        Write-Host 'vegit needs the Visual C++ Redistributable: winget install Microsoft.VCRedist.2015+.x64' -ForegroundColor Yellow
        Write-Host '  or https://aka.ms/vs/17/release/vc_redist.x64.exe' -ForegroundColor Yellow
    }
    Write-Host 'Run vegit inside a git repository (open a new terminal if this one does not find it).'
}
