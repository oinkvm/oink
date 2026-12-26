# Oink Cleanup

`OinkCleanup.exe` 是 Oink Windows MSI 无法修复或卸载时使用的独立工具。它通过清单请求管理员权限，使用 Win32 界面、静态 MSVC CRT 和 Windows 自带 DLL。构建入口在 `tools/oink-cleanup/build.py`，因此可以独立分发，也能和安装包的构建、发布与回滚分开验证。

- 双击后，确认页列出已发现的 Oink 项目，默认删除全部数据。也可以保留本机身份、配对和设置。清理完成后可复制报告。
- `OinkCleanup.exe --report` 只检查，并写出桌面报告。可从脚本等待该进程，退出码 0 表示检查完成，2 表示报告列有检查错误。命令将同一报告写到可用的标准输出。
- 在已提升的命令行和无桌面会话中，可明确选择 `--remove-all` 或 `--keep-settings` 执行相同清理。退出码 0 表示完成，2 表示仍有错误，3010 表示剩余步骤已登记到重启。
- 保留选项留下默认用户数据目录内的配对和设置文件、布局方案、未确认的身份重建提示及登录前设置和快照（含更换密钥前的上一份快照）。缓存、凭据库、日志、维护事务和机器级更新策略仍清除。重新安装后保留设置的登录用户继续使用原有身份。
- 清理以 Windows 确定的 Program Files、ProgramData 和 ProfileList 中的用户目录为边界。用户选到别处的接收文件、开发用 `OINK_HOME` 目录、系统事件记录和原始 MSI 下载均由各自的所有者管理。
- 初次关闭 Oink 进程后撤下已验证的安装入口。随后用同次文件句柄核对仍在运行的真实映像，处理在第一次扫描结束后启动的 Oink 进程，再清理用户文件和注册。
- 清理关闭 Oink 的更新任务、服务和经映像路径确认的进程。Oink 的 LocalAppData、Roaming 用户资料和云文件中确实被占用的对象按卷和文件身份登记，Windows 重启后由同一续做服务清除原对象及已变空的父目录。登记成功且无其他错误时返回 3010。其他被占文件能重命名时先移入同盘受保护的随机目录，再交给 Windows 在重启后删除。无法安全登记的文件列在完成页和日志里，退出码为 2。关闭相应程序后再次运行清理工具，或重启 Windows 后再次运行。清理器通过 Restart Manager 查询占用者。再次双击时会盘点当时的安装，并等待用户重新确认。 [Windows Restart Manager 查询接口](https://learn.microsoft.com/en-us/windows/win32/api/restartmanager/nf-restartmanager-rmgetlist)
- 清理工具和 0.3.8 MSI 共用 `TaskCleanup.h`。任务计划程序在线时，通过 COM 验证并删除已登记的 Oink 更新任务。再扫描物理任务 XML，核对固定任务名及同次 worker。仅当对同名任务的直接 COM 查询与 TaskCache 名称、路径回读均证实无登记时，才按原句柄删除孤儿文件并回读原名。初次检查或 COM 枚举结束后确认服务已停止时，以同一 XML 归属判定处理实际 GUID 和 Path 对应的离线索引，并回读物理删除结果。XML 已丢失时，只接受 22H2 实测的完整单 Exec Actions v3 记录。最后一份归属证据保留到其他索引的删除已刷盘。任务计划程序的服务配置保持原样。 [Microsoft 任务修复文档](https://learn.microsoft.com/en-us/troubleshoot/windows-client/system-management-components/task-schedular-service-is-not-available)
- 从已经加载的 hive 或离线的 NTUSER.DAT、UsrClass.dat 清理 Windows 集成。只检查模式读取离线 hive 的临时副本，Windows 可以在其中回放 hive 日志。文件删除使用不跟随重解析点的元数据句柄，也不修改任何外部硬链接指向的文件内容或属性。
- 早期 MSI 的开始菜单快捷方式由 Windows Installer 宣告功能生成。在单线程 COM apartment 中读取描述符，检查公开 ProductCode、Feature 和 ComponentCode。通过固定路径保护和文件 ID 校验保证确认和删除指向同一个文件。 [Windows Installer 快捷方式表](https://learn.microsoft.com/en-us/windows/win32/msi/shortcut-table)
- 普通快捷方式必须直接指向安装根中的固定 `oink.exe` 且参数为空。任务栏 AppUserModelID 是分组属性，不能单独识别链接的目标。 [Windows AppUserModelID](https://learn.microsoft.com/en-us/windows/win32/shell/appids)

## Windows Installer 注册

Microsoft 的缺缓存处理办法需要恢复准确的安装源。Windows 10 还有交互式 Program Install and Uninstall 疑难解答，可使用具体 ProductCode。其 Windows 11 指南依赖系统在适当时引导。公开 MSI API 提供原包卸载和按产品族枚举，没有用于任意缺缓存安装的独立程序化注销 API。 [缺缓存文档](https://learn.microsoft.com/en-us/troubleshoot/windows-client/application-management/missing-windows-installer-cache) [Microsoft 疑难解答指南](https://support.microsoft.com/en-us/windows/deployment/install-upgrade/fix-problems-that-block-programs-from-being-installed-or-removed) [MSI API](https://learn.microsoft.com/en-us/windows/win32/msi/installer-function-reference)

清理工具直接处理限定于 Oink UpgradeCode 和已确认 ProductCode 的 per-machine Windows Installer 登记。它还逐个移除该 ProductCode 在 Component 键中的客户端值，保留共享 Component 键及其他产品的值。缓存必须位于系统缓存目录，且为无重解析的普通单链接文件。可读的 MSI 必须匹配 ProductCode 和 UpgradeCode。缓存损坏时，必须由确切 Oink 机器产品登记的 `LocalPackage` 指向该叶，同时所有其他机器及用户产品登记均没有引用同一路径。Windows Installer 私有索引布局是这一应急手段的平台依赖，微软没有提供相应的兼容性承诺。

清理工具只读核对 Installer 登记引用的回滚脚本。在实测的脚本格式中，`ProductInfo` 同时记录精确 ProductCode 和完整的 MSI 8/8/16 版本号。Oink 以该版本号的十进制构建号和固定 UpgradeCode 派生 UUIDv5。字段有效且重算匹配时确认 Oink 归属，早期公开 ProductCode 也可直接识别。格式、文件归属或读取结果存疑时在报告中标记。

扫描及确认清理时都先检查 [Windows Installer 执行互斥量](https://learn.microsoft.com/en-us/windows/win32/msi/-msiexecute-mutex)、InProgress 和 Rollback\Scripts。安装进行中、挂起、等待回滚或无法读取时停止，退出码 2。先用原安装包按 Windows 提示完成或撤销，再运行清理工具。工具不主动调用 MSI 处理挂起安装。检查只反映检查时的状态，清理时不要同时发起新的安装。

## 资源归属与验证

`inventory.h` 是独立工具的资源归属声明。`test_inventory.py` 对照 `packaging/identity.json`、WiX 的机器持久资源，以及服务和应用声明的关键标识。添加已覆盖目录下的安装文件无需增补清理规则。新增服务、快捷方式、防火墙规则、外部目录、机器注册表位置或 WiX 资源类型会使测试失败。新增自定义动作也会使测试失败，评审核对持久对象和清理路径后可登记已审动作。运行时新增写入同样需要核对资源清单。

```powershell
py -3 tools/oink-cleanup/test_inventory.py
py -3 tools/oink-cleanup/build.py <output-directory>
```
