#import <Foundation/Foundation.h>
#import <UserNotifications/UserNotifications.h>
#import <dispatch/dispatch.h>
#include <stdbool.h>
#include <unistd.h>

static NSString *reminderIdentifier(void) {
    return [NSString stringWithFormat:@"utterlane.recording.%d", getpid()];
}

static NSString *updateIdentifier(void) {
    return [NSString stringWithFormat:@"utterlane.update.%d", getpid()];
}

// Do not request permission in the name of a terminal, script runner, or another app. Unbundled binaries use the in-app fallback.
static UNUserNotificationCenter *center(void) {
    NSBundle *bundle = NSBundle.mainBundle;
    if (!bundle.bundleIdentifier.length || ![bundle.bundleURL.pathExtension isEqualToString:@"app"]) return nil;
    return UNUserNotificationCenter.currentNotificationCenter;
}

static bool waitFor(dispatch_semaphore_t signal, unsigned seconds) {
    return dispatch_semaphore_wait(signal, dispatch_time(DISPATCH_TIME_NOW, (int64_t)seconds * NSEC_PER_SEC)) == 0;
}

typedef struct {
    UNAuthorizationStatus authorizationStatus;
    UNNotificationSetting alertSetting;
} UtterlaneSettingsSnapshot;

static bool utterlane_settings(UNUserNotificationCenter *notifications, UtterlaneSettingsSnapshot *outSettings) {
    dispatch_semaphore_t checked = dispatch_semaphore_create(0);
    __block UNAuthorizationStatus authorization = UNAuthorizationStatusNotDetermined;
    __block UNNotificationSetting alert = UNNotificationSettingNotSupported;
    __block bool loaded = false;
    [notifications getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *settings) {
        if (settings) {
            authorization = settings.authorizationStatus;
            alert = settings.alertSetting;
            loaded = true;
        }
        dispatch_semaphore_signal(checked);
    }];
    if (!waitFor(checked, 5) || !loaded) return false;
    outSettings->authorizationStatus = authorization;
    outSettings->alertSetting = alert;
    return true;
}

// Separate permission acquisition from delivery. A notification that is already
// authorized always returns granted here; a freshly granted request also returns
// granted so its caller can continue to submission instead of stopping at the prompt.
static int utterlane_ensure_authorized(UNUserNotificationCenter *notifications, bool requestPermission) {
    UtterlaneSettingsSnapshot settings;
    if (!utterlane_settings(notifications, &settings)) return 0;
    if (settings.authorizationStatus == UNAuthorizationStatusNotDetermined) {
        if (!requestPermission) return 3;
        dispatch_semaphore_t answered = dispatch_semaphore_create(0);
        __block int answer = 0;
        [notifications requestAuthorizationWithOptions:UNAuthorizationOptionAlert completionHandler:^(BOOL granted, NSError *error) {
            answer = error ? 0 : (granted ? 1 : 3);
            dispatch_semaphore_signal(answered);
        }];
        if (!waitFor(answered, 30)) return 0;
        if (answer != 1) return answer;
        // Re-read settings after the grant so a just-authorized notification can be submitted.
        if (!utterlane_settings(notifications, &settings)) return 0;
    }
    if (settings.authorizationStatus != UNAuthorizationStatusAuthorized || settings.alertSetting != UNNotificationSettingEnabled) return 3;
    return 1;
}

static int utterlane_notify(NSString *identifier, NSString *title, bool requestPermission, bool submit, const char *body) {
    @autoreleasepool {
        @try {
            UNUserNotificationCenter *notifications = center();
            if (!notifications) return 0;
            int authorization = utterlane_ensure_authorized(notifications, requestPermission);
            if (authorization != 1) return authorization;
            // A permission-only command has no body to submit.
            if (!submit) return 1;
            UNMutableNotificationContent *content = [UNMutableNotificationContent new];
            content.title = title;
            content.body = body ? [NSString stringWithUTF8String:body] : @"";
            UNNotificationRequest *request = [UNNotificationRequest requestWithIdentifier:identifier content:content trigger:nil];
            dispatch_semaphore_t submitted = dispatch_semaphore_create(0);
            __block BOOL accepted = NO;
            [notifications addNotificationRequest:request withCompletionHandler:^(NSError *error) {
                accepted = error == nil;
                dispatch_semaphore_signal(submitted);
            }];
            return waitFor(submitted, 5) && accepted ? 2 : 4;
        } @catch (NSException *exception) { return 0; }
    }
}

static void utterlane_clear_identifier(NSString *identifier) {
    @autoreleasepool {
        @try {
            UNUserNotificationCenter *notifications = center();
            NSArray *ids = @[identifier];
            [notifications removePendingNotificationRequestsWithIdentifiers:ids];
            [notifications removeDeliveredNotificationsWithIdentifiers:ids];
        } @catch (NSException *exception) { /* The in-app surface has its own lifetime. */ }
    }
}

int utterlane_reminder(bool requestPermission, const char *body) {
    return utterlane_notify(reminderIdentifier(), @"Utterlane · Recording reminder", requestPermission, body != NULL, body);
}

void utterlane_clear_reminder(void) {
    utterlane_clear_identifier(reminderIdentifier());
}

int utterlane_update(bool requestPermission, const char *body) {
    return utterlane_notify(updateIdentifier(), @"Utterlane · Update available", requestPermission, body != NULL, body);
}

void utterlane_clear_update(void) {
    utterlane_clear_identifier(updateIdentifier());
}
