// SPDX-License-Identifier: MIT OR Apache-2.0
// Lightweight macOS non-clobbering .cadf launcher (Cocoa, zero external deps).
// Supports Finder "Open With" (application:openURLs:) and CLI:
//   cadf_launcher [--host autocad|bricscad] <file.cadf> [more.cadf ...]

#import <Cocoa/Cocoa.h>

#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

namespace {

enum class HostKind {
    Auto,
    AutoCAD,
    BricsCAD,
};

bool has_control_chars(const std::string& s) {
    for (unsigned char c : s) {
        if (c < 0x20 || c == 0x7F) {
            return true;
        }
    }
    return false;
}

bool nsstring_has_control_chars(NSString* s) {
    const NSUInteger len = s.length;
    for (NSUInteger i = 0; i < len; ++i) {
        const unichar c = [s characterAtIndex:i];
        if (c < 0x20 || c == 0x7F) {
            return true;
        }
    }
    return false;
}

std::string escape_lisp_path(const std::string& raw) {
    std::string out;
    out.reserve(raw.size() + 8);
    for (char c : raw) {
        if (c == '\n') {
            out += "\\n";
        } else if (c == '\r') {
            out += "\\r";
        } else {
            if (c == '\\' || c == '"') {
                out.push_back('\\');
            }
            out.push_back(c);
        }
    }
    return out;
}

std::string escape_applescript_string(const std::string& raw) {
    std::string out;
    out.reserve(raw.size() + 16);
    for (char c : raw) {
        if (c == '\n') {
            out += "\\n";
        } else if (c == '\r') {
            out += "\\r";
        } else {
            if (c == '\\' || c == '"') {
                out.push_back('\\');
            }
            out.push_back(c);
        }
    }
    return out;
}

NSRunningApplication* find_running_host(HostKind host) {
    NSArray<NSRunningApplication*>* apps = [[NSWorkspace sharedWorkspace] runningApplications];
    for (NSRunningApplication* app in apps) {
        NSString* bid = app.bundleIdentifier ?: @"";
        if (host == HostKind::AutoCAD && [bid hasPrefix:@"com.autodesk.AutoCAD"]) {
            return app;
        }
        if (host == HostKind::BricsCAD &&
            ([bid hasPrefix:@"com.bricsys.BricsCAD"] || [bid hasPrefix:@"com.bricsys.bricscad"])) {
            return app;
        }
    }
    return nil;
}

NSString* find_installed_app_path(HostKind host) {
    NSFileManager* fm = [NSFileManager defaultManager];
    NSArray<NSString*>* candidates = nil;
    if (host == HostKind::AutoCAD) {
        candidates = @[
            @"/Applications/Autodesk/AutoCAD 2025/AutoCAD 2025.app",
            @"/Applications/Autodesk/AutoCAD 2024/AutoCAD 2024.app",
        ];
    } else {
        candidates = @[
            @"/Applications/BricsCAD V25.app",
            @"/Applications/BricsCAD V24.app",
        ];
    }
    for (NSString* path in candidates) {
        if ([fm fileExistsAtPath:path]) {
            return path;
        }
    }
    return nil;
}

HostKind resolve_host(HostKind requested) {
    if (requested != HostKind::Auto) {
        return requested;
    }
    if (find_running_host(HostKind::AutoCAD) != nil) {
        return HostKind::AutoCAD;
    }
    if (find_running_host(HostKind::BricsCAD) != nil) {
        return HostKind::BricsCAD;
    }
    if (find_installed_app_path(HostKind::AutoCAD) != nil) {
        return HostKind::AutoCAD;
    }
    if (find_installed_app_path(HostKind::BricsCAD) != nil) {
        return HostKind::BricsCAD;
    }
    return HostKind::AutoCAD;
}

bool run_process(NSString* launch_path, NSArray<NSString*>* arguments) {
    NSTask* task = [[NSTask alloc] init];
    task.executableURL = [NSURL fileURLWithPath:launch_path];
    task.arguments = arguments;
    NSError* error = nil;
    if (![task launchAndReturnError:&error]) {
        std::fprintf(stderr, "cadf_launcher: failed to launch %s: %s\n",
                     launch_path.UTF8String,
                     error.localizedDescription.UTF8String);
        return false;
    }
    [task waitUntilExit];
    return task.terminationStatus == 0;
}

NSString* write_temp_script(const std::string& lisp_command) {
    NSString* tmp_dir = NSTemporaryDirectory();
    NSString* filename =
        [NSString stringWithFormat:@"cadf_open_%d_%u.scr",
                                   (int)getpid(),
                                   arc4random()];
    NSString* script_path = [tmp_dir stringByAppendingPathComponent:filename];
    NSString* content = [NSString stringWithFormat:@"%s\n", lisp_command.c_str()];
    NSError* error = nil;
    if (![content writeToFile:script_path
                   atomically:YES
                     encoding:NSUTF8StringEncoding
                        error:&error]) {
        std::fprintf(stderr, "cadf_launcher: failed to write temp script: %s\n",
                     error.localizedDescription.UTF8String);
        return nil;
    }
    return script_path;
}

bool dispatch_file(HostKind requested_host, NSString* file_path) {
    if (file_path.length == 0) {
        return false;
    }
    if (nsstring_has_control_chars(file_path)) {
        NSLog(@"cadf_launcher: rejecting file path containing control characters");
        std::fprintf(stderr, "cadf_launcher: rejecting file path containing control characters\n");
        return false;
    }

    NSString* abs_path = [[NSURL fileURLWithPath:file_path] URLByStandardizingPath].path;
    if (abs_path.length == 0) {
        abs_path = file_path;
    }
    if (nsstring_has_control_chars(abs_path)) {
        NSLog(@"cadf_launcher: rejecting standardized path containing control characters");
        std::fprintf(stderr, "cadf_launcher: rejecting standardized path containing control characters\n");
        return false;
    }

    const char* abs_cstr = abs_path.UTF8String;
    if (abs_cstr == nullptr) {
        return false;
    }
    const std::string abs_utf8(abs_cstr);
    if (has_control_chars(abs_utf8)) {
        NSLog(@"cadf_launcher: rejecting UTF-8 path containing control characters");
        std::fprintf(stderr, "cadf_launcher: rejecting UTF-8 path containing control characters\n");
        return false;
    }

    const HostKind host = resolve_host(requested_host);
    const std::string escaped = escape_lisp_path(abs_utf8);
    const std::string lisp_cmd = "(cadf-open-new \"" + escaped + "\")";

    NSRunningApplication* running = find_running_host(host);
    if (running != nil && host == HostKind::AutoCAD) {
        NSString* bundle_id = running.bundleIdentifier ?: @"com.autodesk.AutoCAD";
        const std::string as_cmd = escape_applescript_string(lisp_cmd + "\n");
        NSString* script = [NSString stringWithFormat:
            @"tell application id \"%@\"\n"
             "  activate\n"
             "  do script \"%s\"\n"
             "end tell",
            bundle_id,
            as_cmd.c_str()];
        if (run_process(@"/usr/bin/osascript", @[@"-e", script])) {
            return true;
        }
    }

    NSString* app_path = nil;
    if (running != nil && running.bundleURL != nil) {
        app_path = running.bundleURL.path;
    } else {
        app_path = find_installed_app_path(host);
    }
    if (app_path == nil) {
        std::fprintf(stderr, "cadf_launcher: no supported CAD host installation found\n");
        return false;
    }

    NSString* scr_path = write_temp_script(lisp_cmd);
    if (scr_path == nil) {
        return false;
    }

    NSString* script_flag = (host == HostKind::BricsCAD) ? @"/b" : @"-b";
    return run_process(@"/usr/bin/open",
                       @[@"-a", app_path, @"--args", script_flag, scr_path]);
}

}  // namespace

@interface CadfLauncherDelegate : NSObject <NSApplicationDelegate>
@property(nonatomic, assign) HostKind preferredHost;
@property(nonatomic, assign) BOOL handledOpenEvent;
@end

@implementation CadfLauncherDelegate

- (void)application:(NSApplication*)application openURLs:(NSArray<NSURL*>*)urls {
    self.handledOpenEvent = YES;
    for (NSURL* url in urls) {
        if (url.isFileURL) {
            dispatch_file(self.preferredHost, url.path);
        }
    }
    [application terminate:nil];
}

- (BOOL)application:(NSApplication*)sender openFile:(NSString*)filename {
    self.handledOpenEvent = YES;
    BOOL ok = dispatch_file(self.preferredHost, filename) ? YES : NO;
    [sender terminate:nil];
    return ok;
}

- (void)applicationDidFinishLaunching:(NSNotification*)notification {
    (void)notification;
    if (!self.handledOpenEvent) {
        // Allow queued LaunchServices openURLs events to arrive briefly before exiting.
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(500 * NSEC_PER_MSEC)),
                       dispatch_get_main_queue(), ^{
                           if (!self.handledOpenEvent) {
                               [NSApp terminate:nil];
                           }
                       });
    }
}

@end

int main(int argc, const char* argv[]) {
    @autoreleasepool {
        HostKind host = HostKind::Auto;
        std::vector<std::string> files;

        for (int i = 1; i < argc; ++i) {
            std::string arg = argv[i];
            if (arg == "--host" && i + 1 < argc) {
                std::string val = argv[++i];
                if (val == "autocad") {
                    host = HostKind::AutoCAD;
                } else if (val == "bricscad") {
                    host = HostKind::BricsCAD;
                } else {
                    std::fprintf(stderr, "Usage: cadf_launcher [--host autocad|bricscad] <file.cadf>\n");
                    return 2;
                }
            } else if (arg == "-h" || arg == "--help") {
                std::printf("Usage: cadf_launcher [--host autocad|bricscad] <file.cadf>\n");
                return 0;
            } else if (!arg.empty() && arg[0] == '-') {
                // Ignore macOS LaunchServices flags such as -psn_0_...
                continue;
            } else {
                files.push_back(arg);
            }
        }

        if (!files.empty()) {
            int failures = 0;
            for (const std::string& f : files) {
                NSString* path = [NSString stringWithUTF8String:f.c_str()];
                if (!dispatch_file(host, path)) {
                    ++failures;
                }
            }
            return failures == 0 ? 0 : 1;
        }

        NSApplication* app = [NSApplication sharedApplication];
        CadfLauncherDelegate* delegate = [[CadfLauncherDelegate alloc] init];
        delegate.preferredHost = host;
        app.delegate = delegate;
        [app run];
        return 0;
    }
}
