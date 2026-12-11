#import <Foundation/Foundation.h>
#import <TargetConditionals.h>
#import <UserNotifications/UserNotifications.h>
#include <stdbool.h>

extern void remuda_notification_activate(const char *event_id);

@interface RemudaNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>
@end

@implementation RemudaNotificationDelegate
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))completionHandler {
    UNNotificationPresentationOptions sound =
        notification.request.content.sound ? UNNotificationPresentationOptionSound : 0;
    if (@available(macOS 11.0, iOS 14.0, *)) {
        completionHandler(UNNotificationPresentationOptionBanner |
                          UNNotificationPresentationOptionList | sound);
    } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        completionHandler(UNNotificationPresentationOptionAlert | sound);
#pragma clang diagnostic pop
    }
}

- (void)userNotificationCenter:(UNUserNotificationCenter *)center
didReceiveNotificationResponse:(UNNotificationResponse *)response
         withCompletionHandler:(void (^)(void))completionHandler {
    if ([response.actionIdentifier isEqualToString:UNNotificationDefaultActionIdentifier]) {
        remuda_notification_activate(response.notification.request.identifier.UTF8String);
    }
    completionHandler();
}
@end

bool remuda_notifications_available(void) {
    return NSBundle.mainBundle.bundleIdentifier != nil &&
        [NSBundle.mainBundle.bundlePath.pathExtension isEqualToString:@"app"];
}

static UNUserNotificationCenter *remuda_notification_center(void) {
    if (!remuda_notifications_available()) return nil;
    UNUserNotificationCenter *center = UNUserNotificationCenter.currentNotificationCenter;
    static RemudaNotificationDelegate *delegate;
    if (center.delegate == nil) {
        if (delegate == nil) {
            delegate = [RemudaNotificationDelegate new];
        }
        center.delegate = delegate;
    }
    return center;
}

void remuda_notifications_initialize(void) {
    (void)remuda_notification_center();
}

void remuda_notifications_enable(void) {
    UNUserNotificationCenter *center = remuda_notification_center();
    [center requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
                           completionHandler:^(__unused BOOL granted, __unused NSError *error) {}];
}

void remuda_notifications_show(const char *event_id, const char *title, bool sound) {
    UNUserNotificationCenter *center = remuda_notification_center();
    if (center == nil) return;
    UNMutableNotificationContent *content = [UNMutableNotificationContent new];
    content.title = [NSString stringWithUTF8String:title];
    content.body = @"Open Remuda to view.";
    if (sound) content.sound = UNNotificationSound.defaultSound;
    UNNotificationRequest *request = [UNNotificationRequest
        requestWithIdentifier:[NSString stringWithUTF8String:event_id]
        content:content
        trigger:nil];
    [center addNotificationRequest:request withCompletionHandler:nil];
}
