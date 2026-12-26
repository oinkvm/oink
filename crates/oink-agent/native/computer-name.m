// The computer name in System Settings › General › About. configd reports every
// change to it, so the backend neither polls nor waits for a restart.
#import <Foundation/Foundation.h>
#import <SystemConfiguration/SystemConfiguration.h>
extern void oink_computer_name_changed(void);

bool oink_computer_name(char *out, size_t capacity) {
    NSString *name = CFBridgingRelease(SCDynamicStoreCopyComputerName(NULL, NULL));
    return name.length > 0 && [name getCString:out maxLength:capacity encoding:NSUTF8StringEncoding];
}

static void name_changed(SCDynamicStoreRef store, CFArrayRef keys, void *info) {
    (void)store; (void)keys; (void)info;
    oink_computer_name_changed();
}

// The store lives as long as the backend process.
bool oink_watch_computer_name(void) {
    SCDynamicStoreRef store = SCDynamicStoreCreate(NULL, CFSTR("Oink"), name_changed, NULL);
    if (!store) return false;
    NSString *key = CFBridgingRelease(SCDynamicStoreKeyCreateComputerName(NULL));
    dispatch_queue_t queue = dispatch_queue_create("app.oink.computer-name", DISPATCH_QUEUE_SERIAL);
    if (SCDynamicStoreSetNotificationKeys(store, (__bridge CFArrayRef)@[key], NULL) &&
        SCDynamicStoreSetDispatchQueue(store, queue)) return true;
    CFRelease(store);
    return false;
}
