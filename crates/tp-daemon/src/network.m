// The store, power notifications and shutdown descriptor share a single run loop.
// No callbacks outlive tp_observe_network or run on a Tokio worker.
#import <Foundation/Foundation.h>
#import <SystemConfiguration/SystemConfiguration.h>
#import <IOKit/IOMessage.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#include <arpa/inet.h>

typedef struct {
    void *context;
    void (*report)(void *, const char *, uint32_t, uint32_t);
    SCDynamicStoreRef store;
    io_connect_t power;
    bool sleeping;
} Observer;

static uint32_t ipv4(NSString *value) {
    struct in_addr address;
    return value && inet_pton(AF_INET, value.UTF8String, &address) == 1 ? address.s_addr : 0;
}

static void sample(Observer *observer) {
    @autoreleasepool {
        NSDictionary *global = CFBridgingRelease(SCDynamicStoreCopyValue(
            observer->store, CFSTR("State:/Network/Global/IPv4")));
        NSString *name = global[@"PrimaryInterface"];
        uint32_t address = 0;
        if (name && ![name hasPrefix:@"utun"] && ![name isEqualToString:@"lo0"]) {
            NSString *key = [NSString stringWithFormat:@"State:/Network/Interface/%@/IPv4", name];
            NSDictionary *details = CFBridgingRelease(SCDynamicStoreCopyValue(
                observer->store, (__bridge CFStringRef)key));
            address = ipv4([details[@"Addresses"] firstObject]);
        }
        observer->report(observer->context, name.UTF8String, ipv4(global[@"Router"]), address);
    }
}

static void networkChanged(SCDynamicStoreRef __unused store, CFArrayRef __unused keys, void *info) {
    Observer *observer = info;
    if (!observer->sleeping) sample(observer);
}

static void powerChanged(void *info, io_service_t __unused service, natural_t message, void *argument) {
    Observer *observer = info;
    switch (message) {
    case kIOMessageCanSystemSleep:
        IOAllowPowerChange(observer->power, (intptr_t)argument);
        break;
    case kIOMessageSystemWillSleep:
        observer->sleeping = true;
        IOAllowPowerChange(observer->power, (intptr_t)argument);
        // Invalidate even if the same interface, router and IP return on wake.
        observer->report(observer->context, NULL, 0, 0);
        break;
    case kIOMessageSystemHasPoweredOn:
        if (observer->sleeping) {
            observer->sleeping = false;
            sample(observer);
        }
        break;
    }
}

static void stop(CFFileDescriptorRef __unused fd, CFOptionFlags __unused flags, void *__unused info) {
    CFRunLoopStop(CFRunLoopGetCurrent());
}

void tp_observe_network(int fd, void *context, void (*report)(void *, const char *, uint32_t, uint32_t)) {
    @autoreleasepool {
        Observer observer = { .context = context, .report = report };
        SCDynamicStoreContext callbacks = { .info = &observer };
        observer.store = SCDynamicStoreCreate(NULL, CFSTR("Teleport"), networkChanged, &callbacks);
        if (!observer.store) return;
        CFRunLoopRef loop = CFRunLoopGetCurrent();
        CFRunLoopSourceRef network = SCDynamicStoreCreateRunLoopSource(NULL, observer.store, 0);
        CFFileDescriptorRef shutdown = CFFileDescriptorCreate(NULL, fd, false, stop, NULL);
        CFRunLoopSourceRef source = shutdown ? CFFileDescriptorCreateRunLoopSource(NULL, shutdown, 0) : NULL;
        IONotificationPortRef port = NULL;
        io_object_t notifier = IO_OBJECT_NULL;
        observer.power = IORegisterForSystemPower(&observer, &port, powerChanged, &notifier);
        if (network && source && observer.power && SCDynamicStoreSetNotificationKeys(observer.store,
                (__bridge CFArrayRef)@[@"State:/Network/Global/IPv4"],
                (__bridge CFArrayRef)@[@"State:/Network/Interface/[^/]+/IPv4"])) {
            CFRunLoopAddSource(loop, network, kCFRunLoopDefaultMode);
            CFRunLoopAddSource(loop, source, kCFRunLoopDefaultMode);
            CFFileDescriptorEnableCallBacks(shutdown, kCFFileDescriptorReadCallBack);
            CFRunLoopAddSource(loop, IONotificationPortGetRunLoopSource(port), kCFRunLoopDefaultMode);
            sample(&observer);
            CFRunLoopRun();
        }
        if (observer.power) {
            IODeregisterForSystemPower(&notifier);
            IOServiceClose(observer.power);
        }
        if (port) IONotificationPortDestroy(port);
        if (shutdown) {
            CFFileDescriptorInvalidate(shutdown);
            CFRelease(shutdown);
        }
        if (source) CFRelease(source);
        if (network) {
            CFRunLoopSourceInvalidate(network);
            CFRelease(network);
        }
        CFRelease(observer.store);
    }
}
