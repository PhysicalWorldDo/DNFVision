// DDS/BC7 and BC7Prep decoding adapted from KoishiEx's portable texture codec.
// bcdec: MIT; BC7Prep inverse transform: Apache-2.0. See ../codec/ notices.
#include "dnflib.h"
#include "../codec/Bc7Prep.h"
#define BCDEC_STATIC
#define BCDEC_IMPLEMENTATION
#include "../codec/bcdec/bcdec.h"
#include <cstdlib>
#include <cstring>
#include <climits>
#include <new>
#include <vector>

static uint32_t u32(const uint8_t *p) {
    return uint32_t(p[0]) | uint32_t(p[1])<<8 | uint32_t(p[2])<<16 | uint32_t(p[3])<<24;
}

static bool is_prep_header(const uint8_t *header, size_t length, size_t blocks) {
    if (length < 48 || u32(header) != 0x7bc) return false;
    if (u32(header+4) & ~uint32_t(0x100ff)) return false;
    uint64_t total=0,bytes=0;
    for (size_t m=0;m<10;++m) { uint64_t count=u32(header+8+m*4); total+=count; bytes+=count*(m==9?4:16); }
    return total==blocks && bytes+(total+1)/2==length-48;
}

static bool unpack_prep(const uint8_t *header, size_t length, size_t blocks, std::vector<uint8_t> &raw) {
    if (!is_prep_header(header,length,blocks)) return false;
    uint32_t flags=u32(header+4);
    size_t counts[10],offsets[10],used[10]={};
    size_t bytes=0;
    for(size_t m=0;m<10;++m){counts[m]=u32(header+8+m*4);bytes+=counts[m]*(m==9?4:16);}
    const uint8_t *p=header+48, *modes=p+size_t(bytes);
    size_t end=0;
    for(size_t m=0;m<10;++m){offsets[m]=end;end+=counts[m]*(m==9?4:16);}
    for(size_t i=0;i<blocks;++i){size_t mode=(modes[i/2]>>((i%2)*4))&15;if(mode>=10)return false;++used[mode];}
    for(size_t m=0;m<10;++m)if(used[m]!=counts[m])return false;
    std::memset(used,0,sizeof used);
    const size_t split[10]={8,8,12,12,6,8,8,12,0,0};
    raw.resize(blocks*16);
    for(size_t i=0;i<blocks;++i){
        size_t mode=(modes[i/2]>>((i%2)*4))&15,n=used[mode]++,stride=mode==9?4:16;
        uint8_t record[16]={};
        if(flags&(1u<<mode)){
            size_t k=split[mode];
            std::memcpy(record,p+offsets[mode]+n*k,k);
            std::memcpy(record+k,p+offsets[mode]+counts[mode]*k+n*(stride-k),stride-k);
        }else std::memcpy(record,p+offsets[mode]+n*stride,stride);
        auto block=KoishiPrep::prepDecodeBlock(int(mode),record,(flags&0x10000)!=0);
        for(size_t j=0;j<8;++j){raw[i*16+j]=uint8_t(block.first>>(j*8));raw[i*16+8+j]=uint8_t(block.second>>(j*8));}
    }
    return true;
}

static bool is_standard_mip_chain(uint32_t w, uint32_t h, uint32_t levels, size_t length) {
    if (!levels) levels=1;
    if (levels>32) return false;
    uint64_t bytes=0;
    for(uint32_t i=0;i<levels;++i){
        bytes+=uint64_t((w+3)/4)*((h+3)/4)*16;
        if(w==1 && h==1 && i+1<levels)return false;
        w=w>1?w/2:1;h=h>1?h/2:1;
    }
    return bytes==length;
}

extern "C" DnfError dnf_bc7_decode_dds_limited(const uint8_t *dds,size_t length,size_t limit,uint8_t **output,int *width,int *height) {
    try {
        if(length<148 || u32(dds+4)!=124 || u32(dds+76)!=32 || u32(dds+84)!=0x30315844) return DNF_ERR_INVALID_FORMAT;
        if((u32(dds+128)!=98 && u32(dds+128)!=99) || u32(dds+132)!=3 || (u32(dds+136)&4) || u32(dds+140)!=1) return DNF_ERR_UNSUPPORTED_VERSION;
        uint32_t w=u32(dds+16),h=u32(dds+12);
        if(!w || !h || uint64_t(w)*h>INT_MAX/4u) return DNF_ERR_INVALID_FORMAT;
        size_t rgba_size=size_t(w)*h*4, bw=(size_t(w)+3)/4,bh=(size_t(h)+3)/4,blocks=bw*bh,block_bytes=blocks*16;
        if(rgba_size>limit)return DNF_ERR_LIMIT_EXCEEDED;
        const uint8_t *data=dds+148;
        size_t data_size=length-148;
        std::vector<uint8_t> prepared;
        // Standard BC7 (including mipmaps) can collide with the magic. Validate the full Prep header.
        if(data_size!=block_bytes && data_size>=4 && u32(data)==0x7bc){
            if(is_prep_header(data,data_size,blocks)){
                if(block_bytes>limit-rgba_size)return DNF_ERR_LIMIT_EXCEEDED;
                if(!unpack_prep(data,data_size,blocks,prepared))return DNF_ERR_INVALID_FORMAT;
                data=prepared.data();data_size=prepared.size();
            }else if(!is_standard_mip_chain(w,h,u32(dds+28),data_size))return DNF_ERR_INVALID_FORMAT;
        }
        if(data_size<block_bytes)return DNF_ERR_INVALID_FORMAT;
        uint8_t *rgba=static_cast<uint8_t*>(std::malloc(rgba_size));
        if(!rgba)return DNF_ERR_OOM;
        for(size_t by=0;by<bh;++by)for(size_t bx=0;bx<bw;++bx){
            uint64_t aligned[2];uint8_t tile[64];
            std::memcpy(aligned,data+(by*bw+bx)*16,16);
            bcdec_bc7(aligned,tile,16);
            for(size_t y=0;y<4 && by*4+y<h;++y)for(size_t x=0;x<4 && bx*4+x<w;++x)
                std::memcpy(rgba+((by*4+y)*w+bx*4+x)*4,tile+(y*4+x)*4,4);
        }
        *output=rgba;*width=int(w);*height=int(h);return DNF_OK;
    }catch(const std::bad_alloc &){return DNF_ERR_OOM;}catch(...){return DNF_ERR_INVALID_FORMAT;}
}

extern "C" DnfError dnf_dxt_decode_dds_limited(const uint8_t *dds,size_t length,size_t limit,uint8_t **output,int *width,int *height) {
    try {
        if(!dds || !output || !width || !height || length<128 || u32(dds)!=0x20534444 || u32(dds+4)!=124 || u32(dds+76)!=32 || !(u32(dds+80)&4)) return DNF_ERR_INVALID_FORMAT;
        const uint32_t fourcc=u32(dds+84);
        const bool bc1=fourcc==0x31545844,bc2=fourcc==0x33545844,bc3=fourcc==0x35545844;
        if(!bc1 && !bc2 && !bc3)return DNF_ERR_UNSUPPORTED_VERSION;
        if(u32(dds+24)>1 || (u32(dds+112)&0x20fe00))return DNF_ERR_UNSUPPORTED_VERSION;
        const uint32_t w=u32(dds+16),h=u32(dds+12);
        if(!w || !h || uint64_t(w)*h>INT_MAX/4u)return DNF_ERR_INVALID_FORMAT;
        const size_t rgba_size=size_t(w)*h*4,block_size=bc1?8:16,bw=(size_t(w)+3)/4,bh=(size_t(h)+3)/4;
        if(rgba_size>limit)return DNF_ERR_LIMIT_EXCEEDED;
        uint32_t levels=u32(dds+28);if(!levels)levels=1;if(levels>32)return DNF_ERR_INVALID_FORMAT;
        uint64_t expected=0;uint32_t mw=w,mh=h;
        for(uint32_t level=0;level<levels;++level){
            expected+=uint64_t((mw+3)/4)*((mh+3)/4)*block_size;
            if(mw==1 && mh==1 && level+1<levels)return DNF_ERR_INVALID_FORMAT;
            mw=mw>1?mw/2:1;mh=mh>1?mh/2:1;
        }
        if(expected!=length-128)return DNF_ERR_INVALID_FORMAT;
        uint8_t *rgba=static_cast<uint8_t*>(std::malloc(rgba_size));if(!rgba)return DNF_ERR_OOM;
        for(size_t by=0;by<bh;++by)for(size_t bx=0;bx<bw;++bx){
            uint64_t aligned[2]={0,0};uint8_t tile[64];
            std::memcpy(aligned,dds+128+(by*bw+bx)*block_size,block_size);
            if(bc1)bcdec_bc1(aligned,tile,16);else if(bc2)bcdec_bc2(aligned,tile,16);else bcdec_bc3(aligned,tile,16);
            for(size_t y=0;y<4 && by*4+y<h;++y)for(size_t x=0;x<4 && bx*4+x<w;++x)
                std::memcpy(rgba+((by*4+y)*w+bx*4+x)*4,tile+(y*4+x)*4,4);
        }
        *output=rgba;*width=int(w);*height=int(h);return DNF_OK;
    }catch(const std::bad_alloc &){return DNF_ERR_OOM;}catch(...){return DNF_ERR_INVALID_FORMAT;}
}

extern "C" void dnfvision_texture_free(void *output) { std::free(output); }
