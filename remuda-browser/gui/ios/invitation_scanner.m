#import <AVFoundation/AVFoundation.h>
#import <UIKit/UIKit.h>

typedef bool (*RemudaQRResult)(const char *);

@interface RemudaInvitationScanner : UIViewController <AVCaptureMetadataOutputObjectsDelegate>
@property(nonatomic) RemudaQRResult scanned;
@property(nonatomic, strong) AVCaptureSession *session;
@property(nonatomic, strong) AVCaptureVideoPreviewLayer *preview;
@property(nonatomic, strong) UILabel *status;
@property(nonatomic, strong) dispatch_queue_t cameraQueue;
@property(nonatomic) bool accepted;
@end

@implementation RemudaInvitationScanner
- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.blackColor;
    self.session = [[AVCaptureSession alloc] init];
    self.cameraQueue = dispatch_queue_create("dev.remuda.browser.camera", DISPATCH_QUEUE_SERIAL);
    self.preview = [AVCaptureVideoPreviewLayer layerWithSession:self.session];
    self.preview.videoGravity = AVLayerVideoGravityResizeAspectFill;
    [self.view.layer addSublayer:self.preview];

    self.status = [[UILabel alloc] init];
    self.status.text = @"Point the camera at a Remuda invitation QR code.";
    self.status.textColor = UIColor.whiteColor;
    self.status.backgroundColor = [UIColor.blackColor colorWithAlphaComponent:0.75];
    self.status.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
    self.status.textAlignment = NSTextAlignmentCenter;
    self.status.numberOfLines = 0;
    self.status.translatesAutoresizingMaskIntoConstraints = NO;
    [self.view addSubview:self.status];

    UIButton *cancel = [UIButton buttonWithType:UIButtonTypeSystem];
    UIButtonConfiguration *button = UIButtonConfiguration.filledButtonConfiguration;
    button.title = @"Cancel";
    cancel.configuration = button;
    cancel.translatesAutoresizingMaskIntoConstraints = NO;
    [cancel addTarget:self action:@selector(cancelScan) forControlEvents:UIControlEventTouchUpInside];
    [self.view addSubview:cancel];
    UILayoutGuide *safe = self.view.safeAreaLayoutGuide;
    [NSLayoutConstraint activateConstraints:@[
        [self.status.topAnchor constraintEqualToAnchor:safe.topAnchor constant:16],
        [self.status.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:16],
        [self.status.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-16],
        [cancel.centerXAnchor constraintEqualToAnchor:safe.centerXAnchor],
        [cancel.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor constant:-16],
    ]];
}

// Keep the capture preview aligned on iOS 15 and later.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
- (void)viewDidLayoutSubviews {
    [super viewDidLayoutSubviews];
    self.preview.frame = self.view.bounds;
    AVCaptureConnection *connection = self.preview.connection;
    if (!connection.isVideoOrientationSupported) return;
    switch (self.view.window.windowScene.interfaceOrientation) {
        case UIInterfaceOrientationLandscapeLeft:
            connection.videoOrientation = AVCaptureVideoOrientationLandscapeLeft;
            break;
        case UIInterfaceOrientationLandscapeRight:
            connection.videoOrientation = AVCaptureVideoOrientationLandscapeRight;
            break;
        case UIInterfaceOrientationPortraitUpsideDown:
            connection.videoOrientation = AVCaptureVideoOrientationPortraitUpsideDown;
            break;
        default:
            connection.videoOrientation = AVCaptureVideoOrientationPortrait;
    }
}

#pragma clang diagnostic pop

- (void)viewDidAppear:(BOOL)animated {
    [super viewDidAppear:animated];
    [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL allowed) {
        dispatch_async(dispatch_get_main_queue(), ^{
            if (self.view.window == nil || self.isBeingDismissed) return;
            if (allowed) {
                [self startCamera];
            } else {
                self.status.text = @"Allow camera access in Settings to scan an invitation.";
            }
        });
    }];
}

- (void)viewWillDisappear:(BOOL)animated {
    [super viewWillDisappear:animated];
    dispatch_async(self.cameraQueue, ^{
        [self.session stopRunning];
    });
}

- (void)startCamera {
    dispatch_async(self.cameraQueue, ^{
        AVCaptureSession *session = self.session;
        if (session.inputs.count == 0) {
            AVCaptureDevice *device = [AVCaptureDevice defaultDeviceWithMediaType:AVMediaTypeVideo];
            AVCaptureDeviceInput *input = device == nil ? nil
                : [AVCaptureDeviceInput deviceInputWithDevice:device error:NULL];
            AVCaptureMetadataOutput *output = [[AVCaptureMetadataOutput alloc] init];
            if (input == nil || ![session canAddInput:input]) {
                [self cameraUnavailable];
                return;
            }
            [session beginConfiguration];
            [session addInput:input];
            if (![session canAddOutput:output]) {
                [session removeInput:input];
                [session commitConfiguration];
                [self cameraUnavailable];
                return;
            }
            [session addOutput:output];
            if (![output.availableMetadataObjectTypes containsObject:AVMetadataObjectTypeQRCode]) {
                [session removeOutput:output];
                [session removeInput:input];
                [session commitConfiguration];
                [self cameraUnavailable];
                return;
            }
            [output setMetadataObjectsDelegate:self queue:dispatch_get_main_queue()];
            output.metadataObjectTypes = @[AVMetadataObjectTypeQRCode];
            [session commitConfiguration];
        }
        [session startRunning];
        dispatch_async(dispatch_get_main_queue(), ^{ [self.view setNeedsLayout]; });
    });
}

- (void)cameraUnavailable {
    dispatch_async(dispatch_get_main_queue(), ^{
        self.status.text = @"The camera is unavailable. You can paste the invitation instead.";
    });
}

- (void)cancelScan {
    [self dismissViewControllerAnimated:YES completion:nil];
}

- (void)captureOutput:(AVCaptureMetadataOutput *)output
    didOutputMetadataObjects:(NSArray<__kindof AVMetadataObject *> *)objects
    fromConnection:(AVCaptureConnection *)connection {
    if (self.accepted || self.isBeingDismissed || self.view.window == nil) return;
    for (AVMetadataObject *object in objects) {
        if (![object isKindOfClass:AVMetadataMachineReadableCodeObject.class]) continue;
        const char *value = ((AVMetadataMachineReadableCodeObject *)object).stringValue.UTF8String;
        if (value == NULL) continue;
        if (self.scanned(value)) {
            self.accepted = true;
            [self dismissViewControllerAnimated:YES completion:nil];
            return;
        }
        self.status.text = @"This QR code is not a valid Remuda invitation.";
    }
}
@end

bool remuda_ios_scan_invitation(void *rawView, RemudaQRResult scanned) {
    UIView *view = (__bridge UIView *)rawView;
    UIViewController *presenter = view.window.rootViewController;
    if (presenter == nil || presenter.presentedViewController != nil) return false;
    RemudaInvitationScanner *scanner = [[RemudaInvitationScanner alloc] init];
    scanner.scanned = scanned;
    scanner.modalPresentationStyle = UIModalPresentationFullScreen;
    [presenter presentViewController:scanner animated:YES completion:nil];
    return true;
}
