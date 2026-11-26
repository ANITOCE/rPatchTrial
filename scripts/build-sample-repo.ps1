<#
.SYNOPSIS
Builds the deterministic shipping-threshold sample repository.

.DESCRIPTION
Copies `tasks/shipping-threshold/repo-src` into a local Git repository and
creates exactly one commit with a fixed author, committer, timestamp and
message. Two runs on any machine produce the same commit SHA, which is the
`baseline.commit` recorded in `tasks/shipping-threshold/task.json`.

The destination defaults to `target/sample-repos/shipping-threshold`. When
`task.json` already records a baseline commit, the script fails if the rebuilt
commit differs from it.

Rebuilding replaces the whole history at the destination, so records written
against an earlier baseline can no longer be regraded there. An existing
destination is only replaced with `-Force`; otherwise the script refuses when
its HEAD differs from the commit `task.json` records.

.PARAMETER Destination
Repository directory to (re)create. Defaults to the generated path under
`target/sample-repos`.

.PARAMETER Force
Replace an existing destination even when its HEAD is a different baseline.

.EXAMPLE
pwsh -File scripts/build-sample-repo.ps1
#>
[CmdletBinding()]
param(
    [string]$Destination,
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $Destination) {
    $Destination = Join-Path $repoRoot 'target/sample-repos/shipping-threshold'
}
$source = Join-Path $repoRoot 'tasks/shipping-threshold/repo-src'
$taskFile = Join-Path $repoRoot 'tasks/shipping-threshold/task.json'

if (-not (Test-Path -LiteralPath $source -PathType Container)) {
    throw "source directory is missing: $source"
}

function Invoke-Git {
    param([string[]]$Arguments)

    $output = & git @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "git $($Arguments -join ' ') failed with exit code $LASTEXITCODE"
    }
    return ($output -join "`n")
}

$fixedName = 'rPatchTrial Sample'
$fixedEmail = 'sample@rpatchtrial.local'
$fixedDate = '2026-01-01T00:00:00+0000'
$env:GIT_AUTHOR_NAME = $fixedName
$env:GIT_AUTHOR_EMAIL = $fixedEmail
$env:GIT_AUTHOR_DATE = $fixedDate
$env:GIT_COMMITTER_NAME = $fixedName
$env:GIT_COMMITTER_EMAIL = $fixedEmail
$env:GIT_COMMITTER_DATE = $fixedDate
$env:GIT_CONFIG_NOSYSTEM = '1'
$env:GIT_TERMINAL_PROMPT = '0'

if (Test-Path -LiteralPath $Destination) {
    # Read the existing HEAD through git so work-tree roots and bare
    # repositories are both covered. A plain directory that merely sits inside
    # another repository is not a baseline here and is simply replaced.
    $existingHead = ''
    $previousErrorAction = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $isBare = (& git -c safe.bareRepository=all -C $Destination rev-parse --is-bare-repository 2>$null | Out-String).Trim()
        $isRepositoryRoot = $false
        if ($LASTEXITCODE -eq 0 -and $isBare -eq 'true') {
            $isRepositoryRoot = $true
        }
        elseif ($LASTEXITCODE -eq 0) {
            $top = (& git -c safe.bareRepository=all -C $Destination rev-parse --show-toplevel 2>$null | Out-String).Trim()
            if ($LASTEXITCODE -eq 0 -and $top) {
                $isRepositoryRoot = ((Resolve-Path -LiteralPath $top).Path -eq (Resolve-Path -LiteralPath $Destination).Path)
            }
        }
        if ($isRepositoryRoot) {
            $headOutput = & git -c safe.bareRepository=all -C $Destination rev-parse HEAD 2>$null
            if ($LASTEXITCODE -eq 0) {
                $existingHead = ($headOutput | Out-String).Trim()
            }
        }
    }
    catch {
        $existingHead = ''
    }
    finally {
        $ErrorActionPreference = $previousErrorAction
    }
    $recorded = ''
    if (Test-Path -LiteralPath $taskFile -PathType Leaf) {
        $recorded = (Get-Content -LiteralPath $taskFile -Raw | ConvertFrom-Json).baseline.commit
    }
    if (-not $Force -and $existingHead -and $recorded -and $existingHead -ne $recorded) {
        throw "destination $Destination holds baseline $existingHead but task.json records $recorded; records written against the old baseline would stop being regradable. Re-run with -Force to replace the history."
    }
    Remove-Item -LiteralPath $Destination -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $Destination | Out-Null
Copy-Item -Path (Join-Path $source '*') -Destination $Destination -Recurse -Force

Invoke-Git @('init', '--quiet', '--initial-branch=main', '--object-format=sha1', $Destination) | Out-Null
Invoke-Git @('-C', $Destination, 'config', 'core.autocrlf', 'false') | Out-Null
Invoke-Git @('-C', $Destination, 'config', 'core.eol', 'lf') | Out-Null
Invoke-Git @('-C', $Destination, 'config', 'commit.gpgsign', 'false') | Out-Null
Invoke-Git @('-C', $Destination, 'config', 'user.name', $fixedName) | Out-Null
Invoke-Git @('-C', $Destination, 'config', 'user.email', $fixedEmail) | Out-Null

Invoke-Git @('-C', $Destination, 'add', '--all') | Out-Null
Invoke-Git @(
    '-C', $Destination,
    '-c', 'core.hooksPath=',
    'commit', '--quiet', '--no-verify',
    '-m', 'Add shipping fee calculation'
) | Out-Null

$commit = (Invoke-Git @('-C', $Destination, 'rev-parse', 'HEAD')).Trim()
if ($commit -notmatch '^[0-9a-f]{40}$') {
    throw "unexpected commit id: $commit"
}
Invoke-Git @('-C', $Destination, 'cat-file', '-e', "$commit^{commit}") | Out-Null

$status = (Invoke-Git @('-C', $Destination, 'status', '--porcelain')).Trim()
if ($status) {
    throw "sample repository is not clean:`n$status"
}
$commitCount = (Invoke-Git @('-C', $Destination, 'rev-list', '--count', 'HEAD')).Trim()
if ($commitCount -ne '1') {
    throw "sample repository must have exactly one commit, found $commitCount"
}
$refs = (Invoke-Git @('-C', $Destination, 'for-each-ref', '--contains', $commit, '--format=%(refname)')).Trim()
if (-not $refs) {
    throw "commit $commit is not reachable from any reference"
}

if (Test-Path -LiteralPath $taskFile -PathType Leaf) {
    $recorded = (Get-Content -LiteralPath $taskFile -Raw | ConvertFrom-Json).baseline.commit
    if ($recorded -ne $commit) {
        throw "task.json records baseline $recorded but the deterministic build produced $commit"
    }
}

$relative = [System.IO.Path]::GetRelativePath($repoRoot, $Destination)
Write-Output "repository: $relative"
Write-Output "commit: $commit"
Write-Output "refs: $($refs -join ', ')"
