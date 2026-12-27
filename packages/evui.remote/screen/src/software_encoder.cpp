// 用 OpenH264 压，只靠处理器。
#include <codec_api.h>

#include "encoder.h"

namespace {
class Software : public Encoder {
public:
    ~Software() override {
        if (!made_) return;
        made_->Uninitialize();
        WelsDestroySVCEncoder(made_);
    }

    bool start(const Wish& w, std::string& why) {
        if (WelsCreateSVCEncoder(&made_) != 0 || !made_) {
            why = "编码器没有准备好";
            return false;
        }
        int quiet = WELS_LOG_QUIET;
        made_->SetOption(ENCODER_OPTION_TRACE_LEVEL, &quiet);
        SEncParamExt p;
        made_->GetDefaultParams(&p);
        // “屏幕”那一种要多花一倍处理器，滚动时反而更糊。
        p.iUsageType = CAMERA_VIDEO_REAL_TIME;
        p.iPicWidth = w.width;
        p.iPicHeight = w.height;
        p.fMaxFrameRate = float(w.fps);
        p.iTargetBitrate = w.kbps * 1000;
        p.iMaxBitrate = UNSPECIFIED_BIT_RATE;
        p.iRCMode = RC_TIMESTAMP_MODE;
        p.bEnableFrameSkip = false;
        p.iMinQp = 18;
        p.iMaxQp = 42;
        p.iComplexityMode = LOW_COMPLEXITY;
        p.iEntropyCodingModeFlag = 1;
        p.uiIntraPeriod = 0; // 什么时候来关键帧由外面说
        p.iNumRefFrame = 1;
        p.eSpsPpsIdStrategy = CONSTANT_ID;
        p.iMultipleThreadIdc = 1;
        p.bEnableBackgroundDetection = false;
        p.bEnableAdaptiveQuant = false;
        p.bEnableSceneChangeDetect = false;
        p.iIdrBitrateRatio = 400;
        SSpatialLayerConfig& l = p.sSpatialLayers[0];
        l.iVideoWidth = w.width;
        l.iVideoHeight = w.height;
        l.fFrameRate = p.fMaxFrameRate;
        l.iSpatialBitrate = p.iTargetBitrate;
        l.iMaxSpatialBitrate = UNSPECIFIED_BIT_RATE;
        l.uiProfileIdc = PRO_HIGH;
        // 写明颜色怎么算的，不让播放的人猜。
        l.bVideoSignalTypePresent = true;
        l.uiVideoFormat = VF_UNDEF;
        l.bFullRange = false;
        l.bColorDescriptionPresent = true;
        l.uiColorPrimaries = CP_BT709;
        l.uiTransferCharacteristics = TRC_BT709;
        l.uiColorMatrix = CM_BT709;
        if (made_->InitializeExt(&p) != cmResultSuccess) {
            why = "编码器不接受这个大小：" + std::to_string(w.width) + "×" + std::to_string(w.height);
            return false;
        }
        return true;
    }

    const char* name() const override { return "software"; }

    bool encode(const Yuv& picture, uint32_t at_ms, bool& key, std::vector<uint8_t>& out) override {
        SSourcePicture p{};
        p.iColorFormat = videoFormatI420;
        p.iPicWidth = picture.width();
        p.iPicHeight = picture.height();
        p.iStride[0] = picture.stride();
        p.iStride[1] = p.iStride[2] = picture.color_stride();
        p.pData[0] = picture.y();
        p.pData[1] = picture.u();
        p.pData[2] = picture.v();
        p.uiTimeStamp = at_ms;
        if (key) made_->ForceIntraFrame(true);
        SFrameBSInfo info{};
        if (made_->EncodeFrame(&p, &info) != cmResultSuccess) return false;
        key = info.eFrameType == videoFrameTypeIDR;
        if (info.eFrameType == videoFrameTypeSkip) return true;
        for (int i = 0; i < info.iLayerNum; ++i) {
            const SLayerBSInfo& l = info.sLayerInfo[i];
            int size = 0;
            for (int n = 0; n < l.iNalCount; ++n) size += l.pNalLengthInByte[n];
            out.insert(out.end(), l.pBsBuf, l.pBsBuf + size);
        }
        return true;
    }

    void set_kbps(int kbps) override {
        SBitrateInfo b{SPATIAL_LAYER_ALL, kbps * 1000};
        made_->SetOption(ENCODER_OPTION_BITRATE, &b);
    }

    void set_fps(int fps) override {
        float f = float(fps);
        made_->SetOption(ENCODER_OPTION_FRAME_RATE, &f);
    }

private:
    ISVCEncoder* made_ = nullptr;
};
} // namespace

std::unique_ptr<Encoder> software_encoder(const Wish& wish, std::string& why) {
    auto e = std::make_unique<Software>();
    if (!e->start(wish, why)) return nullptr;
    return e;
}
