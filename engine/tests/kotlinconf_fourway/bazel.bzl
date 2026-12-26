"""One Kotlin/JVM compilation with Bazel's persistent worker protocol."""

def _core(ctx):
    jar = ctx.actions.declare_file(ctx.label.name + ".jar")
    args = ctx.actions.args()
    args.add_all(["-no-stdlib", "-no-reflect", "-jvm-target", "21", "-module-name", "KotlinConfApp:core", "-Xmulti-platform"])
    args.add_joined(ctx.files.srcs, join_with = ",", format_joined = "-Xcommon-sources=%s")
    args.add_joined("-classpath", ctx.files.deps, join_with = ":")
    args.add_all(ctx.files.plugins, format_each = "-Xplugin=%s")
    args.add("-d", jar)
    args.add_all(ctx.files.srcs)
    args.use_param_file("@%s", use_always = True)
    args.set_param_file_format("multiline")

    worker_cp = [ctx.file.worker.dirname] + [f.path for f in ctx.files.compiler]
    ctx.actions.run(
        executable = ctx.attr.java_home + "/bin/java",
        tools = [ctx.file.worker] + ctx.files.compiler + ctx.files.plugins,
        inputs = ctx.files.srcs + ctx.files.deps,
        outputs = [jar],
        arguments = [
            "-XX:ActiveProcessorCount=2",
            "-Xmx2g",
            "-Dkotlin.environment.keepalive=true",
            "-cp",
            ":".join(worker_cp),
            "BazelWorker",
            args,
        ],
        mnemonic = "KotlinCore",
        execution_requirements = {"supports-workers": "1"},
    )
    return [DefaultInfo(files = depset([jar]))]

core = rule(
    implementation = _core,
    attrs = {
        "srcs": attr.label_list(allow_files = [".kt"]),
        "deps": attr.label_list(allow_files = [".jar"]),
        "plugins": attr.label_list(allow_files = [".jar"]),
        "compiler": attr.label_list(allow_files = [".jar"]),
        "worker": attr.label(allow_single_file = True),
        "java_home": attr.string(mandatory = True),
    },
)
