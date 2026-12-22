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

static int utterlane_notify(NSString *identifier, NSString *title, bool requestPermission, const char *body) {
    @autoreleasepool {
        @try {
            UNUserNotificationCenter *notifications = center();
            if (!notifications) return 0;
            dispatch_semaphore_t checked = dispatch_semaphore_create(0);
            __block UNNotificationSettings *settings;
            [notifications getNotificationSettingsWithCompletionHandler:^(UNNotificationSettings *value) {
                settings = value;
                dispatch_semaphore_signal(checked);
            }];
            if (!waitFor(checked, 5)) return 0;
            if (settings.authorizationStatus == UNAuthorizationStatusNotDetermined && requestPermission) {
                dispatch_semaphore_t answered = dispatch_semaphore_create(0);
                __block int answer = 0;
                [notifications requestAuthorizationWithOptions:UNAuthorizationOptionAlert completionHandler:^(BOOL granted, NSError *error) {
                    answer = error ? 0 : (granted ? 1 : 3);
                    dispatch_semaphore_signal(answered);
                }];
                return waitFor(answered, 30) ? answer : 0;
            }
            if (settings.authorizationStatus != UNAuthorizationStatusAuthorized || settings.alertSetting != UNNotificationSettingEnabled) return 3;
            if (requestPermission) return 1;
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
    return utterlane_notify(reminderIdentifier(), @"Utterlane · Recording reminder", requestPermission, body);
}

void utterlane_clear_reminder(void) {
    utterlane_clear_identifier(reminderIdentifier());
}

int utterlane_update(bool requestPermission, const char *body) {
    return utterlane_notify(updateIdentifier(), @"Utterlane · Update available", requestPermission, body);
}

void utterlane_clear_update(void) {
    utterlane_clear_identifier(updateIdentifier());
}
