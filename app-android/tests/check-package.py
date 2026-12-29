#!/usr/bin/env python3
"""Check Android package sources without building or installing an APK."""

import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
NAMESPACE = "{http://schemas.android.com/apk/res/android}"
PACKAGE = "dev.i234.rabbithole"
SLOTS = [f"R{index}" for index in range(12)]
NETWORK_PERMISSIONS = {
    ("android.permission.INTERNET", None),
    ("android.permission.ACCESS_NETWORK_STATE", None),
}
BROWSER_PERMISSIONS = NETWORK_PERMISSIONS | {
    ("android.permission.READ_EXTERNAL_STORAGE", "28"),
    ("android.permission.WRITE_EXTERNAL_STORAGE", "28"),
    ("android.permission.POST_NOTIFICATIONS", None),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def attributes(element):
    return {key[len(NAMESPACE):]: value for key, value in element.attrib.items() if key.startswith(NAMESPACE)}


def component_name(name, package):
    return package + name if name.startswith(".") else name


def check_manifest(directory, package, entry, permissions, view_categories):
    manifest = ET.parse(ROOT / directory / "AndroidManifest.xml").getroot()
    require(manifest.get("package") == package, f"Unexpected application ID in {directory}")
    require("sharedUserId" not in attributes(manifest), f"Shared UID declared in {directory}")
    declarations = [node for node in manifest if node.tag.startswith("uses-permission")]
    requested = {(attributes(node).get("name"), attributes(node).get("maxSdkVersion")) for node in declarations}
    require(requested == permissions and len(declarations) == len(permissions)
            and all(node.tag == "uses-permission" for node in declarations),
            f"Unexpected permissions in {directory}")

    application = manifest.find("application")
    require(application is not None, f"Missing application in {directory}")
    require(len(application.findall("activity")) == 2, f"Unexpected activity count in {directory}")
    require(all(node.tag in {"activity", "service", "profileable"} for node in application),
            f"Unexpected application component in {directory}")
    activity, restart = application.findall("activity")
    declaration = attributes(restart)
    declaration["name"] = component_name(declaration.get("name", ""), package)
    require(declaration == {"name": f"{PACKAGE}.RestartActivity", "process": ":restart", "exported": "false",
                            "excludeFromRecents": "true", "taskAffinity": ""} and len(restart) == 0,
            f"Unexpected restart activity in {directory}")
    entry_attrs = attributes(activity)
    require(component_name(entry_attrs.get("name", ""), package) == f"{PACKAGE}.{entry}"
            and entry_attrs.get("exported") == "true" and "process" not in entry_attrs,
            f"Unexpected activity entry in {directory}")

    filters = {}
    for intent_filter in activity.findall("intent-filter"):
        actions = intent_filter.findall("action")
        require(len(actions) == 1, f"Unexpected intent filter in {directory}")
        action = attributes(actions[0]).get("name")
        require(action not in filters, f"Duplicate {action} intent filter in {directory}")
        categories = {attributes(node).get("name") for node in intent_filter.findall("category")}
        data = [attributes(node) for node in intent_filter.findall("data")]
        filters[action] = (categories, sorted(data, key=lambda match: match.get("scheme", "")))
    expected_filters = {"android.intent.action.MAIN": ({"android.intent.category.LAUNCHER"}, [])}
    if view_categories is not None:
        expected_filters["android.intent.action.VIEW"] = (view_categories, [{"scheme": "http"}, {"scheme": "https"}])
    require(filters == expected_filters, f"Unexpected activity intent filters in {directory}")

    services = application.findall("service")
    # WebGL's GPU process: the only service that is not isolated, and it may
    # never run in the browser's own process.
    require(len(services) == len(SLOTS) + 1, f"Unexpected service count in {directory}")
    declaration = attributes(services[0])
    declaration["name"] = component_name(declaration.get("name", ""), package)
    require(declaration == {"name": f"{PACKAGE}.GpuService", "process": ":gpu", "exported": "false"}
            and len(services[0]) == 0, f"Unexpected GPU service in {directory}")
    services = services[1:]
    for index, (service, slot) in enumerate(zip(services, SLOTS)):
        declaration = attributes(service)
        declaration["name"] = component_name(declaration.get("name", ""), package)
        require(declaration == {
            "name": f"{PACKAGE}.IsolatedRenderer${slot}",
            "process": f":renderer{index}",
            "isolatedProcess": "true",
            "exported": "false",
        } and len(service) == 0, f"Unexpected renderer service {slot} in {directory}")


def check_java_slots():
    renderer = ROOT / "isolated/java/dev/i234/rabbithole/IsolatedRenderer.java"
    source = renderer.read_text(encoding="utf-8")
    classes = re.findall(r"public static final class (R\d+) extends IsolatedRenderer\b", source)
    require(classes == SLOTS, "Unexpected isolated renderer classes")
    array = re.search(r"\bSLOTS\s*=\s*\{([^}]*)\}", source)
    require(array is not None, "Missing Java renderer slots array")
    require([entry.strip() for entry in array[1].split(",")] == [f"{slot}.class" for slot in SLOTS],
            "Java renderer slots array differs from the manifests")


def check_build_selection():
    build = ROOT / "build-apk.sh"
    selector, marker, _ = build.read_text(encoding="utf-8").partition("\n# Target toolchain setup\n")
    require(bool(marker), "Missing boundary between package selection and toolchain setup")
    report = '\nprintf "%s\\n" "$MANIFEST" "${RH_ANDROID_LAB-}" "${RH_ANDROID_PREVIEW-}" "${RH_APK_TEST-}" "${JAVA_SOURCES[@]}"'

    def select(**mode):
        return subprocess.run(["bash", "-c", selector + report, str(build)],
                              env=mode, capture_output=True, text=True, check=False)

    defaults = [str(ROOT / "java"), str(ROOT / "isolated/java")]
    ordinary = [str(ROOT / "android/AndroidManifest.xml"), "", "", "", *defaults]
    for result in (select(), select(RH_ANDROID_LAB="", RH_ANDROID_PREVIEW="")):
        require(result.returncode == 0 and result.stdout.splitlines() == ordinary,
                "Unexpected ordinary package build selection")
    for directory, variable in (("lab", "RH_ANDROID_LAB"), ("preview", "RH_ANDROID_PREVIEW")):
        for mode in ("isolated", "threads"):
            result = select(**{variable: mode})
            expected = [str(ROOT / directory / "AndroidManifest.xml"),
                        mode if directory == "lab" else "", mode if directory == "preview" else "",
                        "1", *defaults, str(ROOT / directory / "java")]
            require(result.returncode == 0 and result.stdout.splitlines() == expected,
                    f"Unexpected {directory} {mode} build selection")
        result = select(**{variable: "invalid"})
        require(result.returncode != 0 and f"{variable} must be" in result.stderr,
                f"Invalid {directory} build mode accepted")
    result = select(RH_ANDROID_LAB="isolated", RH_ANDROID_PREVIEW="threads")
    require(result.returncode != 0 and "cannot be used together" in result.stderr,
            "Combined lab and preview build accepted")


def main():
    check_manifest("android", PACKAGE, "MainActivity", BROWSER_PERMISSIONS,
                   {"android.intent.category.BROWSABLE", "android.intent.category.DEFAULT"})
    check_manifest("preview", f"{PACKAGE}.preview", "PreviewActivity", BROWSER_PERMISSIONS, set())
    check_manifest("lab", f"{PACKAGE}.lab", "LabActivity", NETWORK_PERMISSIONS, None)
    check_java_slots()
    check_build_selection()
    print("Android package checks passed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, ET.ParseError) as exc:
        sys.exit(f"FAIL {exc}")
