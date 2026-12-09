// SPDX-License-Identifier: GPL-3.0-or-later
// Modified for Takeaway, 2026. Origin and copyright are in THIRD_PARTY_NOTICES.md.

#import "AudioEngineGuard.h"

#if !__has_feature(objc_arc)
#error "AudioEngineGuard needs ARC"
#endif

NSErrorDomain const TakeawayAudioEngineErrorDomain = @"TakeawayAudioEngine";

static BOOL TakeawayFail(NSException *exception, NSError **error) {
  if (error) {
    NSString *reason = exception.reason ?: exception.name;
    *error = [NSError errorWithDomain:TakeawayAudioEngineErrorDomain
                                 code:1
                             userInfo:@{
                               NSLocalizedDescriptionKey : reason,
                               @"exceptionName" : exception.name,
                             }];
  }
  return NO;
}

@implementation AVAudioEngine (TakeawayGuarded)

- (AVAudioInputNode *)takeaway_inputNodeWithError:(NSError **)error {
  @try {
    return self.inputNode;
  } @catch (NSException *exception) {
    TakeawayFail(exception, error);
    return nil;
  }
}

- (BOOL)takeaway_attachNode:(AVAudioNode *)node error:(NSError **)error {
  @try {
    [self attachNode:node];
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

- (BOOL)takeaway_detachNode:(AVAudioNode *)node error:(NSError **)error {
  @try {
    [self detachNode:node];
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

- (BOOL)takeaway_connect:(AVAudioNode *)node
                  to:(AVAudioNode *)target
              format:(AVAudioFormat *)format
               error:(NSError **)error {
  @try {
    [self connect:node to:target format:format];
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

- (BOOL)takeaway_startWithError:(NSError **)error {
  @try {
    return [self startAndReturnError:error];
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

- (BOOL)takeaway_stopWithError:(NSError **)error {
  @try {
    [self stop];
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

@end

@implementation AVAudioNode (TakeawayGuarded)

- (AVAudioFormat *)takeaway_outputFormatForBus:(AVAudioNodeBus)bus error:(NSError **)error {
  @try {
    return [self outputFormatForBus:bus];
  } @catch (NSException *exception) {
    TakeawayFail(exception, error);
    return nil;
  }
}

- (AVAudioFormat *)takeaway_inputFormatForBus:(AVAudioNodeBus)bus error:(NSError **)error {
  @try {
    return [self inputFormatForBus:bus];
  } @catch (NSException *exception) {
    TakeawayFail(exception, error);
    return nil;
  }
}

- (BOOL)takeaway_installTapOnBus:(AVAudioNodeBus)bus
                  bufferSize:(AVAudioFrameCount)bufferSize
                      format:(AVAudioFormat *)format
                       block:(AVAudioNodeTapBlock)block
                       error:(NSError **)error {
  @try {
    [self installTapOnBus:bus bufferSize:bufferSize format:format block:block];
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

- (BOOL)takeaway_removeTapOnBus:(AVAudioNodeBus)bus error:(NSError **)error {
  @try {
    [self removeTapOnBus:bus];
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

@end

@implementation AVAudioInputNode (TakeawayGuarded)

- (BOOL)takeaway_setVoiceProcessing:(BOOL)enabled
                advancedDucking:(BOOL)advancedDucking
                          error:(NSError **)error {
  @try {
    if (![self setVoiceProcessingEnabled:enabled error:error]) return NO;
    if (enabled) {
      self.voiceProcessingAGCEnabled = NO;
      AVAudioVoiceProcessingOtherAudioDuckingConfiguration ducking = {
          .enableAdvancedDucking = advancedDucking,
          .duckingLevel = AVAudioVoiceProcessingOtherAudioDuckingLevelMin,
      };
      self.voiceProcessingOtherAudioDuckingConfiguration = ducking;
    }
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

- (BOOL)takeaway_readVoiceProcessingDucking:
            (AVAudioVoiceProcessingOtherAudioDuckingConfiguration *)ducking
                                    agc:(BOOL *)agc
                                  error:(NSError **)error {
  @try {
    *ducking = self.voiceProcessingOtherAudioDuckingConfiguration;
    *agc = self.voiceProcessingAGCEnabled;
    return YES;
  } @catch (NSException *exception) {
    return TakeawayFail(exception, error);
  }
}

@end
