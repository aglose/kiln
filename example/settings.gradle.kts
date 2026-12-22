pluginManagement { includeBuild("build-logic") }
dependencyResolutionManagement { repositories { mavenCentral() } }
rootProject.name = "example"
include(":core", ":feature", ":app")
