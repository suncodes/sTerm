param([string]$Agent)
# 仅当前 sTerm Shell 内的包装；不写入用户 profile 或 CLI 配置。
function Invoke-sTermAgent {
    param([string]$Kind, [object[]]$NativeArguments)
    $requestHeaders = @{ Authorization = "Bearer " + $env:STERM_SHELL_TOKEN }
    $arguments = @($NativeArguments | ForEach-Object { [string]$_ })
    $request = @{agent=$Kind;cwd=$ExecutionContext.SessionState.Path.CurrentLocation.ToString();args=$arguments}
    if ($Kind -eq "agy") {
        $native = Get-Command agy.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1
        $request.program = $native.Source
    }
    try {
        $launch = Invoke-RestMethod -Uri ($env:STERM_SHELL_BRIDGE + "/launch") -Method Post -Headers $requestHeaders -ContentType "application/json; charset=utf-8" -Body ($request | ConvertTo-Json -Compress) -TimeoutSec 45 -ErrorAction Stop
    } catch {
        $global:LASTEXITCODE = 1
        throw
    }
    if ([string]::IsNullOrWhiteSpace($launch.program) -or (-not $launch.passthrough -and [string]::IsNullOrWhiteSpace($launch.runtimeId))) {
        throw "sTerm 返回的 Agent 启动信息不完整"
    }
    if ($launch.passthrough) {
        if ($launch.message) { Write-Host $launch.message -ForegroundColor DarkGray }
        & $launch.program @arguments
        return
    }
    $process = $null
    try {
        $info = New-Object System.Diagnostics.ProcessStartInfo
        $info.FileName = $launch.program
        $info.Arguments = $launch.commandLine
        $info.WorkingDirectory = $launch.cwd
        $info.UseShellExecute = $false
        foreach ($entry in $launch.env) { $info.EnvironmentVariables[$entry[0]] = $entry[1] }
        $process = [System.Diagnostics.Process]::Start($info)
        if (-not $process) { throw "无法启动 Agent" }
        try {
            Invoke-RestMethod -Uri ($env:STERM_SHELL_BRIDGE + "/started") -Method Post -Headers $requestHeaders -ContentType "application/json; charset=utf-8" -Body (@{runtimeId=$launch.runtimeId;pid=$process.Id} | ConvertTo-Json -Compress) -TimeoutSec 8 -ErrorAction Stop | Out-Null
        } catch {
            if (-not $process.HasExited) { $process.Kill() }
            throw
        }
        $process.WaitForExit()
        $global:LASTEXITCODE = $process.ExitCode
    } finally {
        if ($process) { $process.Dispose() }
        try {
            Invoke-RestMethod -Uri ($env:STERM_SHELL_BRIDGE + "/finish") -Method Post -Headers $requestHeaders -ContentType "application/json; charset=utf-8" -Body (@{runtimeId=$launch.runtimeId} | ConvertTo-Json -Compress) -TimeoutSec 8 -ErrorAction Stop | Out-Null
        } catch { Write-Verbose "sTerm Agent 状态同步已断开" }
    }
}
function Invoke-sTermWsl {
    param([object[]]$NativeArguments)
    $nativeArguments = @($NativeArguments | ForEach-Object { [string]$_ })
    $requestHeaders = @{ Authorization = "Bearer " + $env:STERM_SHELL_TOKEN }
    $managed = $false
    try {
        $request = @{args=$nativeArguments;cwd=$ExecutionContext.SessionState.Path.CurrentLocation.ToString()} | ConvertTo-Json -Compress
        $launch = Invoke-RestMethod -Uri ($env:STERM_SHELL_BRIDGE + "/wsl") -Method Post -Headers $requestHeaders -ContentType "application/json; charset=utf-8" -Body $request -TimeoutSec 45
        if (-not $launch.passthrough) { $nativeArguments = @($launch.args); $managed = $true }
    } catch {
        $reason = "启动失败"
        if ($_.ErrorDetails.Message) {
            try { $reason = ($_.ErrorDetails.Message | ConvertFrom-Json).message } catch { $reason = "宿主响应无法读取" }
        }
        if ($reason.Length -gt 300) { $reason = $reason.Substring(0, 300) }
        Write-Host "sTerm：WSL Agent 正文接入未启用（$reason），继续原生 WSL。" -ForegroundColor DarkGray
    }
    try {
        & "$env:WINDIR/System32/wsl.exe" @nativeArguments
        $global:LASTEXITCODE = $LASTEXITCODE
    } finally {
        if ($managed) {
            try { Invoke-RestMethod -Uri ($env:STERM_SHELL_BRIDGE + "/linux-finish") -Method Post -Headers $requestHeaders -TimeoutSec 5 | Out-Null }
            catch { Write-Verbose "sTerm WSL 接入已断开" }
        }
    }
}
if ($Agent -eq "wsl") {
    Invoke-sTermWsl -NativeArguments $args
} elseif ($Agent) {
    Invoke-sTermAgent -Kind $Agent -NativeArguments $args
} else {
    function global:claude { Invoke-sTermAgent -Kind "claude" -NativeArguments $args }
    function global:codex { Invoke-sTermAgent -Kind "codex" -NativeArguments $args }
    function global:agy { Invoke-sTermAgent -Kind "agy" -NativeArguments $args }
    function global:wsl { Invoke-sTermWsl -NativeArguments $args }
    # AGY 退出到 Shell 时可能没有 OSC 7501 clear；使用当前会话的提示符标记收尾。
    if (-not (Get-Variable -Name __sterm_shell_prompt -Scope Global -ErrorAction SilentlyContinue)) {
        $global:__sterm_shell_prompt = $function:prompt
        function global:prompt {
            $result = & $global:__sterm_shell_prompt
            [Console]::Write("$([char]27)]133;A$([char]7)")
            $result
        }
    }
}
