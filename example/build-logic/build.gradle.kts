plugins { `java-gradle-plugin` }
gradlePlugin { plugins { create("module") { id = "example.module"; implementationClass = "ModulePlugin" } } }
