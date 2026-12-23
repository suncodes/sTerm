param([string]$ChromePath, [string]$Python="python", [switch]$KeepArtifacts, [switch]$FocusInteractions, [switch]$BackgroundOnly, [switch]$SafetyOnly, [switch]$AccessOnly, [switch]$SessionsOnly, [switch]$AntigravityOnly, [switch]$AntigravityFeishuOnly, [int]$FeishuRelayPort=0, [switch]$AntigravityWslOnly, [string]$WslDistribution="Ubuntu-24.04", [string]$WslNativeTestRoot)
$ErrorActionPreference="Stop"
if($AntigravityFeishuOnly -or $AntigravityWslOnly){$AntigravityOnly=$true}
if($PSVersionTable.PSVersion.Major -lt 7){throw "请使用 PowerShell 7 (pwsh) 运行隔离验证。"}
$workspace=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$volume=& node -e "const fs=require('fs'); process.stdout.write(fs.statSync(process.argv[1]).dev===fs.statSync('C:/').dev?'same':'different')" $workspace
if($LASTEXITCODE -or $volume -ne 'different'){throw "独立验证需要可确认位于非 C 盘的工作区。"}
if(-not $ChromePath -and -not $AccessOnly -and -not $AntigravityOnly){
    $candidates=@("$env:LOCALAPPDATA/Google/Chrome/Application/chrome.exe","$env:ProgramFiles/Google/Chrome/Application/chrome.exe")
    $ChromePath=$candidates | Where-Object {Test-Path -LiteralPath $_ -PathType Leaf} | Select-Object -First 1
}
if(-not $AccessOnly -and -not $AntigravityOnly -and (-not $ChromePath -or [IO.Path]::GetFileName($ChromePath) -ne "chrome.exe")){throw "需要 Google Chrome；请用 -ChromePath 指定，不会使用 Edge。"}
if(-not $AccessOnly -and -not $AntigravityOnly){
    & $Python -c "import websocket"
    if($LASTEXITCODE){throw "需要已有 Python websocket-client 包；脚本不自动安装。"}
}
$task=Join-Path $workspace (".tmp/agent-mode-"+[Guid]::NewGuid().ToString("N"))
$mock=$null;$wslMock=$null;$wslModel=$null;$wslNativeTask=$null;$dev=$null;$oldTemp=$env:TEMP;$oldTmp=$env:TMP;$passed=$false
$devExe=[IO.Path]::GetFullPath("$task/sTerm-Agent-Dev.exe")
function Start-Isolated([string]$Program,[string[]]$Arguments,[hashtable]$Values){
    $info=[Diagnostics.ProcessStartInfo]::new()
    $info.FileName=$Program;$info.WorkingDirectory=$workspace;$info.UseShellExecute=$false;$info.CreateNoWindow=$true
    foreach($argument in $Arguments){$info.ArgumentList.Add($argument)}
    foreach($key in @($info.Environment.Keys)){
        if($key -match "API_KEY|TOKEN|SECRET|PASSWORD|AUTH|PROXY|CODEX|CLAUDE|ANTHROPIC|PI_CODING"){$info.Environment.Remove($key)|Out-Null}
    }
    foreach($entry in $Values.GetEnumerator()){$info.Environment[$entry.Key]=$entry.Value}
    return [Diagnostics.Process]::Start($info)
}
function Drive([hashtable]$Command){
    $raw=& $Python -X utf8 "$PSScriptRoot/agent-mode-drive.py" "$task" ($Command|ConvertTo-Json -Compress)
    if($LASTEXITCODE){throw "隔离驱动失败：$raw"}
    return ($raw|ConvertFrom-Json).result
}
try{
    foreach($name in @("temp","appdata","localappdata","webview","claude","codex","workspace")){New-Item -ItemType Directory -Path "$task/$name" -Force|Out-Null}
    $env:TEMP="$task/temp";$env:TMP="$task/temp"
    $baseEnv=@{TEMP="$task/temp";TMP="$task/temp";NO_PROXY="127.0.0.1,localhost";PYTHONDONTWRITEBYTECODE="1";PYTHONUTF8="1"}
    $mock=Start-Isolated $Python @("-X","utf8","$PSScriptRoot/mock-agent-model.py",$task) $baseEnv
    $deadline=[DateTime]::UtcNow.AddSeconds(10)
    while(-not(Test-Path -LiteralPath "$task/mock-endpoint.json")){
        if($mock.HasExited -or [DateTime]::UtcNow -gt $deadline){throw "本地模拟模型未启动。"}
        Start-Sleep -Milliseconds 100
    }
    $endpoint=(Get-Content -LiteralPath "$task/mock-endpoint.json" -Encoding UTF8 -Raw|ConvertFrom-Json).endpoint
    @{permissions=@{defaultMode="default"};model="haiku";theme="dark";autoUpdates=$false;cacheWarming="off";quietStartup=$true} |
        ConvertTo-Json -Depth 5 | Set-Content -LiteralPath "$task/claude/settings.json" -Encoding UTF8
    $projects=@{}
    $projects[("$task/workspace".Replace("\","/"))]=@{hasTrustDialogAccepted=$true}
    $projects[("$task/workspace" -replace "/","\")]=@{hasTrustDialogAccepted=$true}
    @{
        hasTrustDialogAccepted=$true;hasCompletedOnboarding=$true
        customApiKeyResponses=@{approved=@("isolated-placeholder");rejected=@()}
        projects=$projects;hasSeenAutoDefaultNudge=$true;hasResetAutoModeOptInForDefaultOffer=$true
        officialMarketplaceAutoInstallAttempted=$true;officialMarketplaceAutoInstalled=$false
        officialMarketplaceAutoInstallRetryCount=100;officialMarketplaceAutoInstallNextRetryTime=4102444800000
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath "$task/claude/.claude.json" -Encoding UTF8
    $config=@"
model_provider = "sterm_probe"
model = "probe"
approval_policy = "on-request"
sandbox_mode = "read-only"
[model_providers.sterm_probe]
name = "sTerm isolated mock"
base_url = "$endpoint/v1"
wire_api = "responses"
requires_openai_auth = false
[analytics]
enabled = false
[features]
send_message_to_user_async = true
[feedback]
enabled = false
[history]
persistence = "none"
[projects."$($task.Replace('\','/'))/workspace"]
trust_level = "trusted"
[tui]
screen_reader_detection_done = true
"@
    Set-Content -LiteralPath "$task/codex/config.toml" -Value $config -Encoding UTF8
    @{
        productName="sTerm Agent Dev";mainBinaryName="sTerm-Agent-Dev";identifier="io.github.suncodes.sterm.agent-dev"
        bundle=@{active=$false}
        app=@{appDirectoriesOverride="$task/appdata";windows=@(@{label="main";title="sTerm Agent Dev";visible=$false;width=1150;height=760;decorations=$false;dragDropEnabled=$false})}
    } | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath "$task/tauri.agent-dev.conf.json" -Encoding UTF8
    Push-Location "$workspace"
    try{
        & npm run build
        if($LASTEXITCODE){throw "网页构建失败。"}
        $oldTauriConfig=$env:TAURI_CONFIG
        try{
            $env:TAURI_CONFIG=Get-Content -LiteralPath "$task/tauri.agent-dev.conf.json" -Encoding UTF8 -Raw
            & cargo build --manifest-path "src-tauri/Cargo.toml" --profile agent-test
            if($LASTEXITCODE){throw "独立调试版构建失败。"}
        }finally{$env:TAURI_CONFIG=$oldTauriConfig}
        Copy-Item -LiteralPath "$workspace/src-tauri/target/agent-test/sterm.exe" -Destination "$devExe" -Force
        foreach($name in @("conpty.dll","OpenConsole.exe")){
            Copy-Item -LiteralPath "$workspace/src-tauri/resources/conpty/$name" -Destination "$task/$name" -Force
        }
        if($AntigravityWslOnly){Copy-Item -LiteralPath "$workspace/src-tauri/resources/linux-agent" -Destination "$task/linux-agent" -Recurse}
    }finally{Pop-Location}
    $values=$baseEnv.Clone()
    $values.STERM_DEV_DATA_DIR="$task/appdata";$values.STERM_DEV_PROBE="1"
    $values.STERM_DEV_CAPTURE_TERMINAL="1"
    $values.CODEX_HOME="$task/codex";$values.CLAUDE_CONFIG_DIR="$task/claude"
    $values.CLAUDE_CODE_TMPDIR="$task/temp/claude"
    $values.ANTHROPIC_BASE_URL=$endpoint;$values.ANTHROPIC_API_KEY="sk-ant-sterm-mod-isolated-placeholder"
    $values.CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1";$values.DISABLE_TELEMETRY="1";$values.DISABLE_ERROR_REPORTING="1";$values.DISABLE_AUTOUPDATER="1"
    $values.WEBVIEW2_USER_DATA_FOLDER="$task/webview";$values.APPDATA="$task/appdata";$values.LOCALAPPDATA="$task/localappdata"
    if($AntigravityOnly){
        $agy=Get-Command agy.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1
        $agyProfile="$task/agy-profile"
        $agyData="$agyProfile/.gemini/antigravity-cli"
        New-Item -ItemType Directory -Path "$agyData/cache" -Force|Out-Null
        @{consumerOnboardingComplete=$true;onboardingComplete=$true} | ConvertTo-Json -Compress | Set-Content -LiteralPath "$agyData/cache/onboarding.json" -Encoding UTF8
        @{modelProvider="gemini"} | ConvertTo-Json -Compress | Set-Content -LiteralPath "$agyData/settings.json" -Encoding UTF8
        $values.USERPROFILE=$agyProfile;$values.HOMEDRIVE=[IO.Path]::GetPathRoot($agyProfile).TrimEnd('\');$values.HOMEPATH=$agyProfile.Substring($values.HOMEDRIVE.Length)
        $values.GEMINI_API_KEY="isolated-test-placeholder";$values.GOOGLE_GEMINI_BASE_URL=$endpoint
        $values.HTTP_PROXY=$endpoint;$values.HTTPS_PROXY=$endpoint;$values.ALL_PROXY=$endpoint
        $values.AGY_CLI_DISABLE_AUTO_UPDATE="true"
    }
    if($AntigravityWslOnly){
        foreach($name in @("workspace","temp")){
            New-Item -ItemType Directory -Path "$task/wsl/$name" -Force|Out-Null
        }
        $linuxTask=(& wsl.exe -d "$WslDistribution" --exec wslpath -a -u "$task/wsl").Trim()
        $linuxRepo=(& wsl.exe -d "$WslDistribution" --exec wslpath -a -u "$workspace").Trim()
        $linuxPath=(& wsl.exe -d "$WslDistribution" --exec sh -lc 'printf "%s/.local/bin:%s" "$HOME" "$PATH"').Trim()
        if(-not $linuxTask.StartsWith('/mnt/') -or -not $linuxRepo.StartsWith('/mnt/') -or -not $linuxPath){throw "WSL 隔离目录或 PATH 无效。"}
        $linuxPrivateRoot=$linuxTask
        if($WslNativeTestRoot){
            $nativeName=Split-Path $task -Leaf
            $wslNativeTask=(& wsl.exe -d "$WslDistribution" --exec python3 -B -c 'import os,pathlib,sys; base=pathlib.Path(sys.argv[1]); assert base.is_absolute() and base.resolve()==base and base.stat().st_uid==os.getuid() and not base.stat().st_mode&0o022; task=base/sys.argv[2]; task.mkdir(mode=0o700); print(task)' "$WslNativeTestRoot" "$nativeName").Trim()
            if($LASTEXITCODE -ne 0 -or -not $wslNativeTask.StartsWith("$WslNativeTestRoot/")){throw "WSL 原生隔离目录创建失败。"}
            $linuxPrivateRoot=$wslNativeTask
        }
        $linuxProfile="$linuxPrivateRoot/profile"
        $linuxTemp="$linuxPrivateRoot/temp"
        $linuxRuntime="$linuxPrivateRoot/runtime"
        & wsl.exe -d "$WslDistribution" --exec python3 -B -c 'import json,os,pathlib,sys; os.umask(0o077); root=pathlib.Path(sys.argv[1]); data=root/"profile/.gemini/antigravity-cli"; (data/"cache").mkdir(parents=True,exist_ok=True); (root/"temp").mkdir(exist_ok=True); (root/"runtime").mkdir(exist_ok=True); (data/"cache/onboarding.json").write_text(json.dumps({"consumerOnboardingComplete":True,"onboardingComplete":True})); (data/"settings.json").write_text(json.dumps({"modelProvider":"gemini"}))' "$linuxPrivateRoot"
        if($LASTEXITCODE){throw "WSL AGY 隔离配置初始化失败。"}
        $wslMock=Start-Isolated "wsl.exe" @("-d",$WslDistribution,"--exec","env","HOME=$linuxProfile","TMPDIR=$linuxTemp","PYTHONDONTWRITEBYTECODE=1","python3","-B","$linuxRepo/scripts/mock-agent-model.py",$linuxTask) $baseEnv
        $deadline=[DateTime]::UtcNow.AddSeconds(15)
        while(-not(Test-Path -LiteralPath "$task/wsl/mock-endpoint.json")){
            if($wslMock.HasExited -or [DateTime]::UtcNow -gt $deadline){throw "WSL 模拟模型未启动。"}
            Start-Sleep -Milliseconds 100
        }
        $wslModel=Get-Content -LiteralPath "$task/wsl/mock-endpoint.json" -Encoding UTF8 -Raw|ConvertFrom-Json
        $linuxEnv=@{HOME=$linuxProfile;PATH=$linuxPath;TMPDIR=$linuxTemp;XDG_CACHE_HOME="$linuxProfile/.cache";XDG_CONFIG_HOME="$linuxProfile/.config";XDG_DATA_HOME="$linuxProfile/.local/share";
            GEMINI_API_KEY="isolated-test-placeholder";GOOGLE_GEMINI_BASE_URL=$wslModel.endpoint;HTTP_PROXY=$wslModel.endpoint;HTTPS_PROXY=$wslModel.endpoint;ALL_PROXY=$wslModel.endpoint;NO_PROXY="127.0.0.1,localhost";
            AGY_CLI_DISABLE_AUTO_UPDATE="true";PS1="STERM_AGY_WSL_READY> "}
        $values.STERM_DEV_LINUX_DIR=$linuxRuntime
        $values.STERM_DEV_LINUX_ENV=$linuxEnv|ConvertTo-Json -Compress
    }
    $dev=Start-Isolated "$devExe" @() $values
    $deadline=[DateTime]::UtcNow.AddSeconds(25)
    while(-not(Test-Path -LiteralPath "$task/appdata/probe-ready")){
        if($dev.HasExited){throw "隔离应用已退出：$($dev.ExitCode)"}
        if([DateTime]::UtcNow -gt $deadline){throw "隔离应用未报告驱动就绪。"}
        Start-Sleep -Milliseconds 100
    }
    if($AntigravityOnly){
        $agyArgs=@("-X","utf8","$PSScriptRoot/test-antigravity-agent.py",$task,$agy.Source,$endpoint)
        if($AntigravityFeishuOnly){$agyArgs+=@("--feishu-only",$FeishuRelayPort.ToString())}
        if($AntigravityWslOnly){$agyArgs+=@("--wsl-only",$WslDistribution,"$linuxTask/workspace",$wslModel.endpoint)}
        & $Python @agyArgs
        if($LASTEXITCODE){throw "Antigravity 独立 Agent 接入验证失败。"}
    }elseif($AccessOnly){
        & $Python -X utf8 "$PSScriptRoot/test-agent-access.py" "$task"
        if($LASTEXITCODE){throw "Agent 接入生命周期验证失败。"}
    }else{
        Drive @{action="remote"}|Out-Null
        foreach($row in @(@(900,"claude"),@(901,"codex"),@(902,"claude"),@(903,"codex"))){
            Drive @{action="spawn";tab=$row[0];agent=$row[1];cwd="$task/workspace"}|Out-Null
        }
        $browserArgs=@("-X","utf8","$PSScriptRoot/test-agent-browser.py",$task,$ChromePath)
        if($FocusInteractions){$browserArgs+="--focus-interactions"}
        if($BackgroundOnly){$browserArgs+="--background-only"}
        if($SafetyOnly){$browserArgs+="--safety-only"}
        if($SessionsOnly){$browserArgs+="--sessions-only"}
        & $Python @browserArgs
        if($LASTEXITCODE){throw "Chrome Agent 集成验证失败。"}
    }
    $passed=$true
}finally{
    if($dev -and -not $dev.HasExited){
        try{Drive @{action="stop"}|Out-Null}catch{Write-Warning $_.Exception.Message}
        if(-not $dev.WaitForExit(10000)){
            $expectedExe=$devExe
            if($dev.MainModule.FileName -ne $expectedExe){throw "进程路径不匹配，拒绝结束。"}
            $dev.Kill();$dev.WaitForExit()
        }
    }
    if($mock -and -not $mock.HasExited){$mock.Kill();$mock.WaitForExit()}
    if($wslMock -and -not $wslMock.HasExited){
        if($wslModel){
            $shutdown=@'
import sys, urllib.request, http.client
try:
    urllib.request.build_opener(urllib.request.ProxyHandler({})).open(sys.argv[1]+"/shutdown", timeout=3).read()
except (OSError, http.client.RemoteDisconnected):
    pass
'@
            & wsl.exe -d "$WslDistribution" --exec env "HOME=$linuxProfile" "TMPDIR=$linuxTemp" python3 -B -c $shutdown $wslModel.endpoint
        }
        if(-not $wslMock.WaitForExit(5000)){
            if(-not $wslModel){throw "无法确认 WSL 模拟进程身份，目录保留：$task"}
            & wsl.exe -d "$WslDistribution" --exec python3 -B -c 'import os,pathlib,signal,sys; p=int(sys.argv[1]); args=pathlib.Path(f"/proc/{p}/cmdline").read_bytes().split(b"\0"); assert sys.argv[2].encode() in args; os.kill(p,signal.SIGTERM)' $wslModel.pid.ToString() "$linuxTask"
            if($LASTEXITCODE -ne 0 -or -not $wslMock.WaitForExit(5000)){throw "WSL 模拟进程未结束，目录保留：$task"}
        }
    }
    if($wslNativeTask){
        if($KeepArtifacts){Write-Output "已按参数保留 WSL 原生验证产物：$wslNativeTask"}
        else{
            & wsl.exe -d "$WslDistribution" --exec python3 -B -c 'import os,pathlib,shutil,sys; base=pathlib.Path(sys.argv[1]).resolve(); target=pathlib.Path(sys.argv[2]); assert target.resolve()==target and target.parent==base and target.name.startswith("agent-mode-") and target.stat().st_uid==os.getuid(); shutil.rmtree(target); assert not target.exists()' "$WslNativeTestRoot" "$wslNativeTask"
            if($LASTEXITCODE){throw "WSL 原生验证目录未能清理：$wslNativeTask"}
        }
    }
    $env:TEMP=$oldTemp;$env:TMP=$oldTmp
    if($KeepArtifacts){Write-Output "已按参数保留验证产物：$task"}
    else{
        $expected=[IO.Path]::GetFullPath((Join-Path $workspace ".tmp"))+[IO.Path]::DirectorySeparatorChar
        if(-not $task.StartsWith($expected,[StringComparison]::OrdinalIgnoreCase)){throw "清理目标超出工作区，拒绝删除。"}
        for($attempt=0;$attempt -lt 5;$attempt++){
            try{Remove-Item -LiteralPath "$task" -Recurse -Force -ErrorAction Stop;break}
            catch{if($attempt -eq 4){Write-Warning "临时产物未能清理：$task；$($_.Exception.Message)"};Start-Sleep -Milliseconds 500}
        }
        if(Test-Path -LiteralPath "$task"){throw "临时目录仍存在：$task"}
    }
}
if($passed){
    if($AntigravityWslOnly){Write-Output "PASS 隔离 sTerm + WSL Antigravity；临时进程已退出。"}
    elseif($AntigravityFeishuOnly){Write-Output "PASS 隔离 sTerm + Antigravity 飞书通知；临时进程已退出。"}
    elseif($AntigravityOnly){Write-Output "PASS 隔离 sTerm + Antigravity API Key 终端及网页 Agent 接入；临时进程已退出。"}
    elseif($AccessOnly){Write-Output "PASS 独立 sTerm 接入开关、原生 CLI 生命周期与 Codex 目录筛选；临时进程已退出。"}
    else{Write-Output "PASS 隔离 sTerm + 两个 Claude + 两个 Codex + Google Chrome；临时进程已退出。"}
}
