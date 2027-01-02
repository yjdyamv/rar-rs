# 官方 Rar.exe 的采样剖析

在 Windows x64 上定位 `Rar.exe` 的压缩热点，无需启动 ETW 内核记录器。[ADR 0011 的采样结果](../../../docs/adr/0011-official-shaped-matcher.md#官方的时间花在哪采样剖析)来自这组脚本，测试版本为 7.23。

## 采样

从仓库根目录打开 64 位 PowerShell。把 `$exe` 换成要测的 x64 程序，准备足够大的 `input.bin`，并确认 `out.rar` 不存在。

```powershell
$exe = 'C:\path\to\Rar.exe'
$dir = 'scripts/dev/winrar-profile'
powershell -NoProfile -File "$dir/sample.ps1" -Exe $exe `
  -Args 'a -m3 -md32m -mt1 -y out.rar input.bin' -Out samples.txt
```

`sample.ps1` 启动进程，逐个挂起线程、读取 `RIP` 并恢复线程。`samples.txt` 每行记录相对主模块基址的地址（十六进制）和命中次数。脚本每 64 轮让出约 1 ms，并非每毫秒采样一次。**用样本占比比较热点，另行计时**：挂起线程会影响运行时间。

## 查看热点

用 `ghlab functions --json` 导出同一可执行文件的函数表，保存为 `funcs.json`。`map.ps1` 按 `0x140000000` 换算函数地址，使用前先核对映像基址。

```powershell
powershell -NoProfile -File "$dir/map.ps1" -Funcs funcs.json -Samples samples.txt -Top 25
```

要看函数内的指令分布，先安装 Python 的 `capstone` 包。将 `--fn` 换成上一步列出的函数名，可重复指定。下面的名称来自 7.23。

```powershell
python "$dir/profile.py" --pe $exe --samples samples.txt --funcs funcs.json `
  --fn FUN_1400468d4 --top 20
```
