#import <Foundation/Foundation.h>
#import <TargetConditionals.h>
#import <UserNotifications/UserNotifications.h>
#if TARGET_OS_OSX
#import <AppKit/AppKit.h>
#endif

@interface RemudaNotificationDelegate : NSObject <UNUserNotificationCenterDelegate>
@end

@implementation RemudaNotificationDelegate
- (void)userNotificationCenter:(UNUserNotificationCenter *)center
       willPresentNotification:(UNNotification *)notification
         withCompletionHandler:(void (^)(UNNotificationPresentationOptions))completionHandler {
    if (@available(macOS 11.0, iOS 14.0, *)) {
        completionHandler(UNNotificationPresentationOptionBanner |
                          UNNotificationPresentationOptionList |
                          UNNotificationPresentationOptionSound);
    } else {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        completionHandler(UNNotificationPresentationOptionAlert |
                          UNNotificationPresentationOptionSound);
#pragma clang diagnostic pop
    }
}
@end

static UNUserNotificationCenter *remuda_notification_center(void) {
    if (!NSBundle.mainBundle.bundleIdentifier ||
        ![NSBundle.mainBundle.bundlePath.pathExtension isEqualToString:@"app"]) {
        return nil;
    }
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

void remuda_notifications_enable(void) {
    UNUserNotificationCenter *center = remuda_notification_center();
    [center requestAuthorizationWithOptions:(UNAuthorizationOptionAlert | UNAuthorizationOptionSound)
                           completionHandler:^(__unused BOOL granted, __unused NSError *error) {}];
}

void remuda_notifications_show(const char *event_id, const char *title) {
    UNUserNotificationCenter *center = remuda_notification_center();
    if (center == nil) {
#if TARGET_OS_OSX
        NSBeep();
#endif
        return;
    }
    UNMutableNotificationContent *content = [UNMutableNotificationContent new];
    content.title = [NSString stringWithUTF8String:title];
    content.body = @"Open Remuda to view.";
    content.sound = UNNotificationSound.defaultSound;
    UNNotificationRequest *request = [UNNotificationRequest
        requestWithIdentifier:[NSString stringWithUTF8String:event_id]
        content:content
        trigger:nil];
    [center addNotificationRequest:request withCompletionHandler:nil];
}
