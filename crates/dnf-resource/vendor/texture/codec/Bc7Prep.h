// Scalar inverse transform adapted from CUE4Parse (Apache-2.0) through
// the repository's verified Go implementation. See runtime/THIRD-PARTY.txt.
#pragma once
#include <cstdint>
#include <cstring>
#include <utility>
#include <stdexcept>
namespace KoishiPrep {
static uint64_t prepGet64(const unsigned char *b, int p) { uint64_t n; std::memcpy(&n,b+p,8); return n; }
static uint64_t prepGet32(const unsigned char *b, int p) { uint32_t n; std::memcpy(&n,b+p,4); return n; }
static uint64_t prepGet16(const unsigned char *b, int p) { uint16_t n; std::memcpy(&n,b+p,2); return n; }
static uint64_t prepBitExtract(uint64_t x, unsigned start, unsigned width) { return (x>>start)&((1ULL<<width)-1); }
static uint64_t prepPackedAdd(uint64_t a,uint64_t b,uint64_t msb,uint64_t low) { return ((a&low)+(b&low))^((a^b)&msb); }
static void prepDecorr(uint64_t *r,uint64_t *g,uint64_t *b,uint64_t msb,uint64_t low) { uint64_t y=*r,cr=*g,cb=*b; *r=prepPackedAdd(y,cr,msb,low);*g=y;*b=prepPackedAdd(y,cb,msb,low); }
static void prepDecorr(uint64_t *r,uint64_t *g,uint64_t *b,uint64_t msb) { prepDecorr(r,g,b,msb,~msb); }
static uint64_t prepMode4DecorrFast(uint64_t rgba) { uint64_t y=(rgba&0x3ff)*(1+(1<<10)+(1<<20)); uint64_t c=((rgba>>10)&0x3ff)|(rgba&0xfffff00000ULL);return prepPackedAdd(y,c,0x8421084210ULL,~0x8421084210ULL); }
static uint64_t prepCompact32To7_2x(uint64_t x) { return (x&0x7f)|((x>>25)&0x3f80); }
static uint64_t prepCompact24To7_3x(uint64_t x) { return (x&0x7f)|((x>>17)&0x3f80)|((x>>34)&0x1fc000); }
static uint64_t prepCompact24To7_2x(uint64_t x) { return (x&0x7f)|((x>>17)&0x3f80); }
static uint64_t prepCompact16To1_4x(uint64_t x) { return ((x&0x0001000100010001ULL)*0x0001000200040008ULL)>>48; }
static uint64_t prepCompact16To1_2x(uint64_t x) { return (x&1)|((x>>15)&2); }
static uint64_t prepCompact16To5_4x(uint64_t x) { x&=0x001f001f001f001fULL;x=((x>>11)|x)&0x000003ff000003ffULL;return ((x>>22)|x)&0xfffff; }
static uint64_t prepCompact16To5_2x(uint64_t x) { return (x&0x1f)|((x>>11)&0x3e0); }
static uint64_t prepCompact16To6_4x(uint64_t x) { x=((x>>10)|x)&0x00000fff00000fffULL;return ((x>>20)|x)&0xffffff; }
static uint64_t prepCompact8To7_8x(uint64_t x) { const uint64_t a=0x007f007f007f007fULL,b=0x00003fff00003fffULL,c=0x000000000fffffffULL;x=((x&(a<<8))>>1)|(x&a);x=((x&~b)>>2)|(x&b);return ((x&~c)>>4)|(x&c); }
static uint64_t prepCompact8To7_6x(uint64_t x) { const uint64_t a=0x007f007f007fULL;x=((x&(a<<8))>>1)|(x&a);return (x&0x0000000ffffULL)|((x>>2)&0x0000fffc000ULL)|((x>>4)&0x3fff0000000ULL); }
static uint64_t prepCompact8To1_8x(uint64_t x) { return ((x&0x0101010101010101ULL)*0x0102040810204080ULL)>>56; }
static uint64_t prepExpand4To5_12x(uint64_t x) { x=((x&0x0000ffff00000000ULL)<<8)|((x&0x00000000ffff0000ULL)<<4)|(x&0xffff);const uint64_t a=0x0000ff000ff000ffULL;x=((x&~a)<<2)|(x&a);return x+(x&0x03c0f03c0f03c0f0ULL); }
static uint64_t prepExpand4To5_4x(uint64_t x) { x=((x&0x0ff00)<<2)|(x&0xff);return x+(x&0x3c0f0); }
static uint64_t prepExpand2To6_4x(uint64_t x) { x=((x<<8)|x)&0x0f00f;return ((x<<4)|x)&0xc30c3; }
static uint64_t prepExpand1To5_12x(uint64_t x) { x=((x&0xfff)*0x100010001ULL)&0xf0000f0000fULL;return (x*0x1111)&0x084210842108421ULL; }
static uint64_t prepExpand1To5_4x(uint64_t x) { return ((x&0xf)*0x1111)&0x8421; }
static std::pair<uint64_t,uint64_t> prepDecodeBlock(int mode,const unsigned char *b,bool switchColorspace) {
switch(mode) {
	case 0ULL: {
		auto inLo = prepGet64(b, 0ULL);
		auto inHi = prepGet64(b, 8ULL);
		auto rbits = prepBitExtract(inLo, 0ULL, 24ULL);
		auto gbits = prepBitExtract(inLo, 24ULL, 24ULL);
		auto bbits = prepBitExtract(inLo, 48ULL, 16ULL) | (prepBitExtract(inHi, 0ULL, 8ULL) << 16ULL);
		auto partbits = prepBitExtract(inHi, 8ULL, 4ULL);
		if (switchColorspace) {
			prepDecorr(&rbits, &gbits, &bbits, 0x888888ULL);
		}
		auto lo = uint64_t(1ULL);
		lo |= partbits << 1ULL;
		lo |= rbits << 5ULL;
		lo |= gbits << 29ULL;
		lo |= bbits << 53ULL;
		auto hi = bbits >> 11ULL;
		hi |= inHi & ~uint64_t(0x1fffULL);
		return std::make_pair(lo, hi);
	}
case 1ULL: {
		auto rgbs = prepGet64(b, 0ULL);
		auto extra = prepGet64(b, 8ULL);
		auto rbits = prepCompact16To6_4x((rgbs >> 0ULL) & 0x003f003f003f003fULL);
		auto gbits = prepCompact16To6_4x((rgbs >> 5ULL) & 0x003e003e003e003eULL);
		auto bbits = prepCompact16To6_4x((rgbs >> 10ULL) & 0x003e003e003e003eULL);
		auto expandedGb = prepExpand2To6_4x((extra & 0xffULL));
		gbits |= (expandedGb >> 0ULL) & 0x41041ULL;
		bbits |= (expandedGb >> 1ULL) & 0x41041ULL;
		if (switchColorspace) {
			prepDecorr(&rbits, &gbits, &bbits, 0x820820ULL);
		}
		auto lo = uint64_t(0x2ULL);
		lo |= (extra >> 6ULL) & 0xfcULL;
		lo |= rbits << 8ULL;
		lo |= gbits << 32ULL;
		lo |= bbits << 56ULL;
		auto hi = bbits >> 8ULL;
		hi |= extra & ~uint64_t(0xffffULL);
		return std::make_pair(lo, hi);
	}
case 2ULL: {
		auto endpt0 = prepGet64(b, 0ULL);
		auto endpt1 = prepGet32(b, 0ULL+8ULL);
		auto index = prepGet32(b, 12ULL);
		auto rbits = prepCompact16To5_4x(endpt0>>1ULL) | (prepCompact16To5_2x(endpt1>>1ULL) << 20ULL);
		auto gbits = prepCompact16To5_4x(endpt0>>6ULL) | (prepCompact16To5_2x(endpt1>>6ULL) << 20ULL);
		auto bbits = prepCompact16To5_4x(endpt0>>11ULL) | (prepCompact16To5_2x(endpt1>>11ULL) << 20ULL);
		auto partbits = prepCompact16To1_4x(endpt0) | (prepCompact16To1_2x(endpt1) << 4ULL);
		if (switchColorspace) {
			prepDecorr(&rbits, &gbits, &bbits, 0x21084210ULL);
		}
		auto lo = uint64_t(0x4ULL);
		lo |= partbits << 3ULL;
		lo |= rbits << 9ULL;
		lo |= gbits << 39ULL;
		auto hi = gbits >> 25ULL;
		hi |= bbits << 5ULL;
		hi |= (index & ~uint64_t(7ULL)) << 32ULL;
		return std::make_pair(lo, hi);
	}
case 3ULL: {
		auto endpt0 = prepGet64(b, 0ULL);
		auto endpt1 = prepGet32(b, 0ULL+8ULL);
		auto index = prepGet32(b, 12ULL);
		auto rbits = prepCompact24To7_3x(endpt0>>0ULL) | ((endpt1 & 0x007f00ULL) << (21ULL - 8ULL));
		auto gbits = prepCompact24To7_3x(endpt0>>8ULL) | ((endpt1 & 0x7f0000ULL) << (21ULL - 16ULL));
		auto bbits = prepCompact24To7_2x(endpt0>>16ULL) | (prepCompact24To7_2x(endpt1) << 14ULL);
		auto partbits = prepCompact8To1_8x(endpt0 >> 7ULL);
		if (switchColorspace) {
			prepDecorr(&rbits, &gbits, &bbits, 0x8102040ULL);
		}
		auto lo = uint64_t(0x8ULL);
		lo |= (partbits & 0x3fULL) << 4ULL;
		lo |= rbits << 10ULL;
		lo |= gbits << 38ULL;
		auto hi = gbits >> 26ULL;
		hi |= bbits << 2ULL;
		hi |= (partbits & 0xc0ULL) << 24ULL;
		hi |= index << 32ULL;
		return std::make_pair(lo, hi);
	}
case 4ULL: {
		auto loPtr = 0ULL;
		auto inLo = prepGet32(b, loPtr) + (prepGet16(b, loPtr+4ULL) << 32ULL);
		auto secondPtr = 6ULL;
		auto inHi0 = prepGet16(b, secondPtr);
		auto inHi1 = prepGet64(b, secondPtr+2ULL);
		auto rgba = prepBitExtract(inLo, 2ULL, 40ULL);
		if (switchColorspace) {
			rgba = prepMode4DecorrFast(rgba);
		}
		auto crot = prepBitExtract(inHi0, 0ULL, 2ULL);
		auto shiftAmount = int(((0ULL - crot) & 3ULL) * 10ULL);
		auto xorMask = (rgba ^ (rgba << shiftAmount)) & 0xffc0000000ULL;
		rgba ^= xorMask;
		rgba ^= xorMask >> shiftAmount;
		rgba += rgba & 0x0ffc0000000ULL;
		rgba += rgba & 0x1f000000000ULL;
		rgba |= (((inLo & 3ULL) * 0x21ULL) & 0x41ULL) * 1ULL << 30ULL;
		auto lo = uint64_t(0x10ULL);
		lo |= crot << 5ULL;
		lo |= prepBitExtract(inLo, 42ULL, 1ULL) << 7ULL;
		lo |= rgba << 8ULL;
		lo |= prepBitExtract(inHi0, 2ULL, 14ULL) << 50ULL;
		auto hi = inHi1;
		return std::make_pair(lo, hi);
	}
case 5ULL: {
		auto endpoints = prepGet64(b, 0ULL);
		auto indicesBits = prepGet64(b, 8ULL);
		auto lo = uint64_t(0x20ULL);
		uint64_t hi = 0ULL;
		if (switchColorspace) {
			auto rbits = (endpoints >> 0ULL) & 0x000000fe000000feULL;
			auto gbits = (endpoints >> 8ULL) & 0x000000fe000000feULL;
			auto bbits = (endpoints >> 16ULL) & 0x000000fe000000feULL;
			prepDecorr(&rbits, &gbits, &bbits, 0x8000000080ULL, 0x7e0000007eULL);
			endpoints = rbits | (gbits << 8ULL) | (bbits << 16ULL) | (endpoints & 0xff010101ff010101ULL);
			auto crot = indicesBits & 3ULL;
			auto shiftAmount = int(((0ULL - crot) & 3ULL) << 3ULL);
			auto xorMask = (endpoints ^ (endpoints << shiftAmount)) & 0xff000000ff000000ULL;
			endpoints ^= xorMask;
			endpoints ^= xorMask >> shiftAmount;
			lo |= crot << 6ULL;
			lo |= prepCompact32To7_2x(endpoints>>1ULL) << 8ULL;
			lo |= prepCompact32To7_2x(endpoints>>9ULL) << 22ULL;
			lo |= prepCompact32To7_2x(endpoints>>17ULL) << 36ULL;
			lo |= ((endpoints >> 24ULL) & 0xffULL) << 50ULL;
			lo |= ((endpoints >> 56ULL) & 0x3fULL) << 58ULL;
		} else {
			auto crot = indicesBits & 3ULL;
			auto shiftAmount = int(((0ULL - crot) & 3ULL) << 4ULL);
			auto xorMask = (endpoints ^ (endpoints << shiftAmount)) & 0xffff000000000000ULL;
			endpoints ^= xorMask;
			endpoints ^= xorMask >> shiftAmount;
			lo |= crot << 6ULL;
			lo |= prepCompact8To7_6x(endpoints>>1ULL) << 8ULL;
			lo |= ((endpoints >> 48ULL) & 0xffULL) << 50ULL;
			lo |= ((endpoints >> 56ULL) & 0x3fULL) << 58ULL;
		}
		hi = (endpoints >> 62ULL) & 3ULL;
		hi |= indicesBits & ~uint64_t(3ULL);
		return std::make_pair(lo, hi);
	}
case 6ULL: {
		auto endpoints = prepGet64(b, 0ULL);
		auto indicesBits = prepGet64(b, 8ULL);
		auto lo = uint64_t(0x40ULL);
		if (switchColorspace) {
			auto rbits = prepCompact32To7_2x(endpoints >> 0ULL);
			auto gbits = prepCompact32To7_2x(endpoints >> 8ULL);
			auto bbits = prepCompact32To7_2x(endpoints >> 16ULL);
			auto abits = prepCompact32To7_2x(endpoints >> 24ULL);
			prepDecorr(&rbits, &gbits, &bbits, 0x2040ULL);
			lo |= rbits << 7ULL;
			lo |= gbits << 21ULL;
			lo |= bbits << 35ULL;
			lo |= abits << 49ULL;
		} else {
			auto deint = prepCompact8To7_8x(endpoints);
			lo |= deint << 7ULL;
		}
		lo |= endpoints & (1ULL << 63ULL);
		auto hi = indicesBits;
		return std::make_pair(lo, hi);
	}
case 7ULL: {
		auto prgbs = prepGet64(b, 0ULL);
		auto rest = prepGet32(b, 0ULL+8ULL);
		rest |= prepGet32(b, 12ULL) << 32ULL;
		uint64_t lo = 0ULL, hi = 0ULL;
		if (switchColorspace) {
			auto rbits = prepCompact16To5_4x(prgbs >> 1ULL);
			auto gbits = prepCompact16To5_4x(prgbs >> 6ULL);
			auto bbits = prepCompact16To5_4x(prgbs >> 11ULL);
			auto pbits = prepCompact16To1_4x(prgbs);
			auto abits = prepBitExtract(rest, 8ULL, 20ULL);
			prepDecorr(&rbits, &gbits, &bbits, 0x84210ULL);
			lo = 0x80ULL;
			lo |= prepBitExtract(rest, 28ULL, 6ULL) << 8ULL;
			lo |= rbits << 14ULL;
			lo |= gbits << 34ULL;
			lo |= bbits << 54ULL;
			hi = bbits >> 10ULL;
			hi |= abits << 10ULL;
			hi |= pbits << 30ULL;
		} else {
			auto pbits = prepBitExtract(rest, 8ULL, 4ULL);
			auto rgbbits = prepExpand4To5_12x(prgbs) << 1ULL;
			rgbbits |= prepExpand1To5_12x(rest >> 12ULL);
			auto abits = prepExpand4To5_4x(prgbs>>48ULL) << 1ULL;
			abits |= prepExpand1To5_4x(rest >> 24ULL);
			lo = 0x80ULL;
			lo |= prepBitExtract(rest, 28ULL, 6ULL) << 8ULL;
			lo |= rgbbits << 14ULL;
			hi = rgbbits >> 50ULL;
			hi |= abits << 10ULL;
			hi |= pbits << 30ULL;
		}
		hi |= rest & ~uint64_t(0x3FFFFffffULL);
		return std::make_pair(lo, hi);
	}
case 8ULL: {
		return std::make_pair(prepGet64(b, 0ULL), prepGet64(b, 8ULL));
	}
case 9ULL: {
		uint64_t r = b[0ULL], g = b[1ULL], blue = b[2ULL];
		if (switchColorspace) {
			uint64_t y = r; r = (r+g)&255ULL; g = y; blue = (y+blue)&255ULL;
		}
		const uint64_t bit6 = (0x40ULL << 8ULL) | (0x40ULL << 22ULL) | (0x40ULL << 36ULL);
		const uint64_t lo7 = (0x7fULL << 8ULL) | (0x7fULL << 22ULL) | (0x7fULL << 36ULL);
		auto c = (r << 8ULL) | (g << 22ULL) | (blue << 36ULL);
		auto t = c << 6ULL;
		c = ((c >> 1ULL) & lo7) - (c & ~ lo7);
		c += t + (t & bit6);
		c |= uint64_t(b[3ULL]) << 50ULL;
		return std::make_pair(c | 0x20ULL, 0xaaaaaaacULL);
}
}
throw std::runtime_error("invalid BC7Prep mode");
}
}
