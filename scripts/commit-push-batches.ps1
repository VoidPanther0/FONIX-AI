# Commits all pending changes in batches of N files, pushing after each batch,
# with a delay between batches. node_modules, Rust target/, Python venvs and the
# bundled runtimes are never committed.
param(
    [int]$BatchSize = 1000,
    [int]$DelaySeconds = 60,
    [string]$Message = "chore: commit pending changes",
    [string]$Remote = "origin"
)

$ErrorActionPreference = 'Stop'

$repoRoot = (git rev-parse --show-toplevel).Trim()
Set-Location $repoRoot

function Test-Excluded($path) {
    if ($path -match '(^|/)node_modules(/|$)') { return $true }
    if ($path -match '(^|/)(target|\.stage)(/|$)') { return $true }
    if ($path -match '(^|/)(venv|\.venv)(/|$)') { return $true }
    if ($path -match '(^|/)resources/(computer-runtime|voice-runtime|python-runtime|python-embedded)(/|$)') { return $true }
    return $false
}

$pending = @()
$pending += @(git -c core.quotepath=false ls-files --modified)
$pending += @(git -c core.quotepath=false ls-files --deleted)
$pending += @(git -c core.quotepath=false ls-files --others --exclude-standard)
$pending = @($pending | Where-Object { $_ -and -not (Test-Excluded $_) } | Sort-Object -Unique)

if ($pending.Count -eq 0) {
    Write-Host "Nothing pending to commit."
    return
}

$branch = (git rev-parse --abbrev-ref HEAD).Trim()
$totalBatches = [Math]::Ceiling($pending.Count / $BatchSize)
Write-Host "Pending files: $($pending.Count); batch size: $BatchSize; batches: $totalBatches; pushing to $Remote/$branch"

for ($i = 0; $i -lt $pending.Count; $i += $BatchSize) {
    $end = [Math]::Min($i + $BatchSize - 1, $pending.Count - 1)
    $batch = $pending[$i..$end]
    $batchNum = [int]($i / $BatchSize) + 1

    git add -- @batch
    git commit -m "$Message (batch $batchNum/$totalBatches, $($batch.Count) files)"
    git push $Remote $branch

    Write-Host "Batch $batchNum/$totalBatches committed and pushed ($($batch.Count) files)."

    if ($i + $BatchSize -lt $pending.Count) {
        Write-Host "Waiting $DelaySeconds seconds before next batch..."
        Start-Sleep -Seconds $DelaySeconds
    }
}
