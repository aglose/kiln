_JAVA = read_root_config("kotlinconf", "java")

def _platform_impl(ctx):
    platform = ExecutionPlatformInfo(
        label = ctx.label.raw_target(),
        configuration = ConfigurationInfo(constraints = {}, values = {}),
        executor_config = CommandExecutorConfig(local_enabled = True, remote_enabled = False, use_persistent_workers = True),
    )
    return [DefaultInfo(), ExecutionPlatformRegistrationInfo(platforms = [platform])]

platforms = rule(impl = _platform_impl, attrs = {})

def _compile(ctx):
    worker = cmd_args(
        _JAVA,
        "-XX:ActiveProcessorCount=2", "-Xmx2g", "-Djava.awt.headless=true", "-Dkotlin.environment.keepalive=true",
        "-cp", cmd_args(ctx.attrs.compiler + ctx.attrs.transport, delimiter = ":"),
        "KotlinWorker",
    )
    output = ctx.actions.declare_output("core.jar")
    ctx.actions.run(
        cmd_args(
            "-no-stdlib", "-no-reflect", "-jvm-target", "21", "-module-name", "KotlinConfApp:core",
            "-Xmulti-platform", cmd_args(cmd_args(ctx.attrs.srcs, delimiter = ","), format = "-Xcommon-sources={}"),
            "-classpath", cmd_args(ctx.attrs.deps, delimiter = ":"),
            cmd_args(ctx.attrs.plugin, format = "-Xplugin={}"),
            "-d", output.as_output(), ctx.attrs.srcs,
        ),
        category = "kotlinc",
        exe = WorkerRunInfo(worker = WorkerInfo(exe = worker, concurrency = 1), exe = worker),
    )
    return [DefaultInfo(output)]

kotlin_library = rule(impl = _compile, attrs = {
    "compiler": attrs.list(attrs.source()),
    "deps": attrs.list(attrs.source()),
    "plugin": attrs.source(),
    "srcs": attrs.list(attrs.source()),
    "transport": attrs.list(attrs.source()),
})
