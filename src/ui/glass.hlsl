// Liquid glass: one rounded shape that bends, blurs and lights what lies below it.
//
// Ported from the engine of Liquid Glass UI (https://github.com/bilalgursen/liquid-glass).
// MIT License, Copyright (c) 2026 Bilal Abdullah Gürşen. The full text is in LICENSES.md.
// The look is in the exact constants, so they are the original ones.
//
// Lengths are in design units unless they are called pixels: controls are designed 120 units high.

cbuffer Lens : register(b0) {
    float2 center; // In pixels.
    float unit; // Pixels in one design unit.
    float devicePixel;

    float2 halfSize;
    float radius;
    float bevel;

    // A droplet that separates from the body: where it is, its radius and how soft the bridge is.
    float3 droplet;
    float lightMix;

    float band;
    float refraction;
    float magnify;
    float dispersion;

    float blurCenter;
    float blurEdge;
    float blurShift;
    float tint;

    float frostBlur;
    float frostMix;
    float bendCurve;
    float edgeBand;

    float2 radial;
    float saturation;
    float isClear;

    float rim;
    float rimWidth;
    float fresnelStrength;
    float innerShade;

    float caustic;
    float topReflection;
    float topBase;
    float edgeClear;

    float shadow;
    float shadowSoftness;
    float shadowOffset;
    float shadowFlush;

    float3 surface;
    float cssPixel;

    float3 color;
    float opacity;

    float3 colorEdge;
    float unused;

    float4 border;
    float4 outline;

    float borderWidth;
    float outlineWidth;
    float2 lightDirection;

    float4 glow;
    float4 pressLight;

    // On the line, in the band inside of it, the depth of that band and how much it dims.
    float4 mirror;

    float reach;
    float softness;
    // Where a pixel of the target is in what lies below.
    float2 belowOffset;

    float2 belowScale;
    float2 frostScale;

    // The part of it that can be read, in pixels.
    float4 bounds;

    // Whether it lies on nothing but the panel.
    float isOnPanel;
    float3 unused2;
};

Texture2D below : register(t0);
Texture2D frosted : register(t1);
SamplerState linearClamp : register(s0);

float4 cover(uint index : SV_VertexID) : SV_Position {
    return float4(index == 1 ? 3.0 : -1.0, index == 2 ? -3.0 : 1.0, 0.0, 1.0);
}

// ---- what lies below ----

// What the panel itself looks like is only known to the compositor of Windows, which blurs what is
// behind the window. Here it has the plain color of its surface, and the fourth channel is how much
// of it can be seen. In the end that much of the color is replaced by nothing, so that the real panel
// shows there.
//
// What was drawn so far in front of the panel.
float4 merge(float4 at : SV_Position) : SV_Target {
    // The pixels at its edges continue outside of it, for the smaller levels.
    int3 place = int3(min(at.xy, bounds.zw - 0.5), 0);
    float4 content = below.Load(place);
    float through = 1.0 - content.a;
    return float4(content.rgb + through * surface, through);
}

float4 over(float3 shown, float through) {
    float3 own = clamp(shown - through * surface, 0.0, 1.0);
    // Light on dark glass is brighter than its opacity alone would allow.
    return float4(own, max(1.0 - through, max(max(own.r, own.g), own.b)));
}

struct Covered {
    float4 color : SV_Target0;
    // How much of what was there before is replaced.
    float4 cover : SV_Target1;
};

// The next smaller level, in which every pixel is the average of four. The texture may be larger
// than what is in it, and nothing from out there may get in.
float4 halve(float4 at : SV_Position) : SV_Target {
    return below.SampleLevel(linearClamp, clamp(at.xy * 2.0, 0.5, bounds.zw - 0.5) * belowScale, 0.0);
}

float2 readable(float2 pixel) {
    return (clamp(pixel, bounds.xy + 0.5, bounds.zw - 0.5) + belowOffset);
}

float4 backdrop(float2 local, float level) {
    [branch]
    if (isOnPanel > 0.5) {
        return float4(surface, 1.0);
    }
    return below.SampleLevel(linearClamp, readable(center + local * unit) * belowScale, level);
}

// A blur gathered from 32 places on a spiral. Each one is read from a level about as coarse as the
// places are apart.
float4 frost(float4 at : SV_Position) : SV_Target {
    float2 pixel = at.xy * frostScale;
    float sigma = frostBlur * unit;
    float level = max(log2(sigma * 0.8) - 0.5, 0.0);
    float4 sum = 0.0;
    float total = 0.0;
    [loop] for (int i = 0; i < 32; i++) {
        float f = float(i) + 0.5;
        float r = sqrt(f / 32.0) * 2.5 * sigma;
        float a = f * 2.39996323;
        float w = exp(-0.5 * r * r / (sigma * sigma));
        float2 place = readable(pixel + r * float2(cos(a), sin(a))) * belowScale;
        sum += below.SampleLevel(linearClamp, place, level) * w;
        total += w;
    }
    return sum / total;
}

float4 frostAt(float2 local) {
    return frosted.SampleLevel(linearClamp, (center + local * unit) * frostScale, 0.0);
}

// ---- shape ----

float roundRect(float2 p, float2 b, float r) {
    float2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float melt(float a, float b, float k) {
    float h = clamp(0.5 + 0.5 * (a - b) / k, 0.0, 1.0);
    return lerp(a, b, h) - k * h * (1.0 - h);
}

float shape(float2 p) {
    float body = roundRect(p, halfSize, radius);
    if (droplet.y > 0.0) {
        float d = length(p - float2(droplet.x, 0.0)) - droplet.y;
        body = melt(d, body, max(droplet.z, 1e-3));
    }
    return body;
}

// The body with corners at least as round as the bend is deep, so that it turns smoothly.
float field(float2 p) {
    float most = max(min(halfSize.x, halfSize.y) - 0.5 * devicePixel, 0.0);
    return roundRect(p, halfSize, min(max(radius, band), most));
}

float2 slope(float2 p, float d, float e, bool isField) {
    float2 s = isField
        ? float2(field(p + float2(e, 0.0)) - d, field(p + float2(0.0, e)) - d)
        : float2(shape(p + float2(e, 0.0)) - d, shape(p + float2(0.0, e)) - d);
    return normalize(s + 1e-6);
}

float height(float d) {
    float t = pow(clamp(-d / bevel, 0.0, 1.0), 1.0 / 1.4);
    return sqrt(max(1.0 - (1.0 - t) * (1.0 - t), 0.0));
}

// The original darkens linear colors; on those of the screen the same factor is k^(1/2.2).
float dim(float k) { return pow(clamp(k, 0.0, 1.0), 1.0 / 2.2); }
float3 dim(float3 k) { return pow(clamp(k, 0.0, 1.0), 1.0 / 2.2); }

float luminance(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }

float4 bent(float2 p, float2 bend, float split, float level) {
    float4 seen = backdrop(p + bend, level);
    seen.r = backdrop(p + bend * (1.0 + split), level).r;
    seen.b = backdrop(p + bend * (1.0 - split), level).b;
    return seen;
}

// What surrounds the glass at a point, blurred over the softness of the mirror.
float3 around(float2 p) {
    return backdrop(p, min(log2(max(softness * unit, 1.0)), 4.0)).rgb;
}

float3 gathered(float2 at, float2 across) {
    return around(at) * 0.4 + around(at + across) * 0.3 + around(at - across) * 0.3;
}

Covered lens(float4 position : SV_Position) {
    float2 local = (position.xy - center) / unit;
    float dist = shape(local);
    float ny = local.y / halfSize.y;
    float nx = local.x / halfSize.x;

    // Shadow: tight and ambient, kept near the glass.
    float shade = 0.0;
    [branch]
    if (shadow > 0.0 && dist > -4.0) {
        float fade = smoothstep(-0.1, 0.9, ny) * 0.92 + 0.08;
        float outside = lerp(smoothstep(-4.0, 14.0, dist), 1.0, shadowFlush);
        float near = 1.0 - smoothstep(-6.0, shadowSoftness, shape(local - float2(0.0, shadowOffset)));
        float far = 1.0 - smoothstep(-10.0, shadowSoftness * 1.5,
            shape(local - float2(0.0, shadowOffset * 1.6)));
        shade = clamp((near + far) * shadow * fade * outside, 0.0, 0.85);
    }
    float4 outsideColor = float4(0.0, 0.0, 0.0, 1.0 - dim(1.0 - shade));

    float aa = max(devicePixel * 0.75, 1e-4);
    float mask = 1.0 - smoothstep(-aa, aa, dist);
    [branch]
    if (mask <= 0.0) {
        Covered outside = { outsideColor * opacity, outsideColor.aaaa * opacity };
        return outside;
    }

    // Behind the bevel it is flat, and most of a large piece is.
    [branch]
    if (-dist > bevel && glow.w + pressLight.w + magnify <= 0.0 && radial.x <= 0.0) {
        float3 flat = color;
        float through = 0.0;
        [branch]
        if (isClear > 0.5 && tint < 1.0) {
            float4 behind;
            [branch]
            if (frostBlur > 0.0) {
                behind = frostAt(local);
            } else {
                behind = backdrop(local, max(blurCenter + blurShift, 0.0));
            }
            flat = behind.rgb;
            through = behind.a;
            flat = max(lerp(luminance(flat).xxx, flat, saturation), 0.0);
        }
        float shine = (1.0 - smoothstep(-0.05, 0.75, ny)) * (1.0 - nx * 0.12) * topReflection * 0.6 + topBase;
        float3 dimmed = dim(1.0 - float3(1.0, 1.0, 0.72) * shine);
        flat = lerp(flat * dimmed, color, tint * step(0.5, isClear));
        through *= dimmed.g * (1.0 - tint);
        Covered middle = { over(clamp(flat, 0.0, 1.0), through) * opacity, opacity.xxxx };
        return middle;
    }

    // Normal of the surface, from the height of the bevel.
    const float e = 1.25;
    float h = height(dist);
    float2 grad = float2(
        height(shape(local + float2(e, 0.0))) - h,
        height(shape(local + float2(0.0, e))) - h) / e;
    float3 normal = normalize(float3(-grad * 42.0, 1.0));
    float depth = clamp(1.0 - h, 0.0, 1.0);
    float edge = 1.0 - smoothstep(0.0, bevel * edgeBand, -dist);
    float2 dir = slope(local, dist, e, false);

    float3 glass;
    float through = 0.0;
    [branch]
    if (isClear < 0.5) {
        // Tinted glass: its own color in the middle, thinner towards the rim.
        glass = lerp(surface, color, 1.0 - edge * edgeClear);
    } else {
        float2 bend;
        float2 at = local;
        float bendEdge = edge;
        if (radial.x > 0.0) {
            // Towards the center, strongest at the rim.
            float ratio = clamp(
                1.0 - abs(dist) / (min(halfSize.x, halfSize.y) * edgeBand / 0.35), 0.0, 1.0);
            float k = pow(ratio, bendCurve) * smoothstep(1.5 * cssPixel, -0.5 * cssPixel, dist);
            bend = -local / max(length(local), 1e-4) * k * radial;
            bendEdge = ratio;
        } else {
            // Along the rim. Glass with rather square corners bends deeper than they are round.
            float2 way = dir;
            if (band > 0.0) {
                float inner = field(local);
                way = slope(local, inner, e, true);
                bendEdge = 1.0 - smoothstep(0.0, band, -inner);
            }
            bend = -way * refraction * pow(bendEdge, bendCurve);
            at = local / (magnify * h + 1.0);
        }
        float split = dispersion * 0.35;
        float level = radial.x > 0.0
            ? max(blurShift, 0.0)
            : max(lerp(blurCenter, blurEdge, pow(bendEdge, 1.3)) + blurShift, 0.0);
        float4 behind;
        [branch]
        if (frostBlur > 0.0) {
            behind = frostAt(at + bend);
            [branch]
            if (frostMix < 1.0) {
                behind = lerp(bent(at, bend, split, level), behind, frostMix);
            }
        } else {
            behind = bent(at, bend, split, level);
        }
        glass = behind.rgb;
        through = behind.a;
        glass = max(lerp(luminance(glass).xxx, glass, saturation), 0.0);
    }

    float top = (1.0 - smoothstep(-0.05, 0.75, ny)) * (1.0 - nx * 0.12) * topReflection * 0.6 + topBase;
    float3 dimmed = dim(1.0 - float3(1.0, 1.0, 0.72) * top);
    glass *= dimmed;

    // At rest a thumb is flat and has its own color.
    glass = lerp(glass, lerp(color, colorEdge, pow(depth, 1.6)), tint * step(0.5, isClear));
    through *= dimmed.g * (1.0 - tint);

    // Inner shading: just inside the rim, a wide band on the left, a deep ring.
    float up = clamp(-dir.y, 0.0, 1.0);
    float right = clamp(dir.x, 0.0, 1.0);
    float left = clamp(-dir.x, 0.0, 1.0);
    float down = clamp(dir.y, 0.0, 1.0);
    if (innerShade > 0.0) {
        float inner = smoothstep(bevel * -0.19, bevel * -0.024, dist);
        float shaded = dim(1.0 - inner * (up + left * 0.6 + right * 0.3 + down * 0.15) * innerShade * 2.2);
        float deep = smoothstep(bevel * -0.73, bevel * -0.13, dist);
        shaded *= dim(1.0 - deep * left * innerShade * 2.0);
        float hx = (dist + bevel * 0.45) / (bevel * 0.26);
        float ring = exp(-hx * hx);
        shaded *= dim(1.0 - ring * (right * 0.9 + up * 0.5 + left * 0.4 + down * 0.3) * innerShade * 1.5);
        glass *= shaded;
        through *= shaded;
    }

    // Light on the rim, which leans a little towards the mouse.
    float rimW = max(devicePixel * 1.1, 1.0) * rimWidth;
    [branch]
    if (rim > 0.0) {
        float fresnel = pow(clamp(1.0 - normal.z, 0.0, 1.0), 6.0);
        float rimLine = 1.0 - smoothstep(0.0, rimW * 1.6, abs(dist + rimW * 1.8));
        float fall = exp(-(local.y / 30.0) * (local.y / 30.0));
        float studio = right * right * fall * 0.9 + down * down * 0.2 + left * left * 0.55;
        float lightCos = dot(dir, lightDirection);
        float facing = clamp(lightCos, 0.0, 1.0);
        float away = clamp(-lightCos, 0.0, 1.0);
        float aimed = facing * facing * 0.9 + away * away * 0.55;
        float lean = lightMix * 0.4;
        float rimDir = lerp(studio, aimed, lean);
        float front = lerp(right, facing, lean);
        float back = lerp(left, away, lean);

        // The bevel is a curved mirror: its edge looks far out, and the look shortens with depth.
        float into = clamp(-dist / max(mirror.z, 1e-3), 0.0, 1.0);
        float3 seen = surface;
        float3 under = surface;
        bool mirrors = mirror.x + mirror.y > 0.0 && into < 1.0;
        [branch]
        if (mirrors) {
            const float shares[3] = { 0.25, 0.35, 0.4 };
            float look = reach * (1.0 - into);
            float2 rimAt = local - dir * dist;
            float2 across = float2(-dir.y, dir.x) * softness * 0.7;
            float inside = min(halfSize.x, halfSize.y);
            seen = 0.0;
            under = 0.0;
            [unroll] for (int i = 0; i < 3; i++) {
                float ahead = look * (0.4 + 0.3 * float(i));
                seen += gathered(rimAt + dir * ahead, across) * shares[i];
                under += gathered(rimAt - dir * min(ahead, inside), across) * shares[i];
            }
            float3 lies = abs(under - surface);
            under = lerp(surface, under, smoothstep(0.08, 0.24, max(max(lies.r, lies.g), lies.b)));
        }
        // The far side is lit by what bounces back from the surroundings, and takes their color.
        float seenMax = max(max(seen.r, seen.g), seen.b);
        float3 bounce = lerp(1.0, seen / max(seenMax, 1e-3), smoothstep(0.08, 0.5, seenMax) * isClear);
        float3 rimColor = lerp(1.0, bounce, down * 0.6);
        rimColor = lerp(rimColor, bounce * 0.6, back * 0.85);
        glass += rimColor * (rimLine * rimDir * rim + fresnel * front * fresnelStrength);

        if (mirrors) {
            float3 differs = (seen - under) * 1.8;
            float much = max(max(abs(differs.r), abs(differs.g)), abs(differs.b));
            float3 hue = differs / max(much, 1e-4);
            float inner = (1.0 - into) * mirror.y * smoothstep(0.0, rimW * 1.8, -dist);
            float mirrored = min(max(rimLine * mirror.x, inner), 1.0) * min(much, 1.0);
            glass *= 1.0 - max(-hue, 0.0) * mirrored * mirror.w;
            glass += max(clamp(under + hue, 0.0, 1.0) - glass, 0.0) * mirrored;
        }
    }

    // The flash of a press: it brightens what is there and keeps its color.
    if (glow.w > 0.0) {
        float2 away = (local - glow.xy) / max(glow.z, 1.0);
        float light = max(luminance(glass), 1e-4);
        glass *= pow(light, 1.0 / (1.0 + glow.w * exp(-dot(away, away)))) / light;
    }
    // The light while it is held: white that falls off evenly.
    if (pressLight.w > 0.0) {
        float white = pressLight.w * max(1.0 - length(local - pressLight.xy) / max(pressLight.z, 1e-3), 0.0);
        glass = lerp(glass, 1.0, min(white, 1.0));
        through *= 1.0 - min(white, 1.0);
    }

    glass += float3(1.0, 0.92, 0.86) * smoothstep(0.72, 0.98, depth) * down * caustic;

    float bordered = smoothstep(-borderWidth - aa, -borderWidth + aa, dist) * border.a
        * step(1e-4, borderWidth);
    float outlined = smoothstep(-outlineWidth - aa, -outlineWidth + aa, dist) * outline.a
        * step(1e-4, outlineWidth);
    glass = lerp(lerp(glass, border.rgb, bordered), outline.rgb, outlined);
    through *= (1.0 - bordered) * (1.0 - outlined);
    Covered result;
    result.color = lerp(outsideColor, over(clamp(glass, 0.0, 1.0), through), mask) * opacity;
    result.cover = lerp(outsideColor.a, 1.0, mask) * opacity;
    return result;
}

// ---- the panel leans in ----

cbuffer Lean : register(b1) {
    // In pixels: the point it leans towards, where that ends, and how hard it moves.
    float2 leanPoint;
    float leanReach;
    float leanScale;

    float leanSpan;
    float leanPull;
    float leanHaze;
    float crestFront;

    float crestWidth;
    float crestStrength;
    // Pixels at a scale of 100 %.
    float leanUnit;
    // How round the corners of the panel are.
    float leanCorner;

    float2 leanTexture;
    float2 leanUnused2;
};

float4 page(float2 pixel, float level) {
    return below.SampleLevel(linearClamp, clamp(pixel, 0.5, bounds.zw - 0.5) * leanTexture, level);
}

// What is around a point is drawn in towards it; then it lets go, and a ripple runs outwards.
Covered lean(float4 at : SV_Position) {
    float2 d = at.xy - leanPoint;
    float distance = length(d);
    float2 dir = distance > 0.001 ? d / distance : 0.0;
    float within = 1.0 - smoothstep(0.6 * leanReach, leanReach, distance);
    float near = exp(-distance / (0.45 * leanSpan));
    float2 move = d * leanPull * 0.16 * near;
    float blur = leanHaze * leanScale * near * near
        * smoothstep(48.0 * leanUnit, 48.0 * leanUnit + 0.22 * leanSpan, distance);
    float u = (distance - crestFront) / max(crestWidth, 1.0);
    float crest = exp(-u * u);
    float t = abs((u + 2.6) / 1.4);
    float trough = exp(-t * t);
    move += dir * (trough * 8.0 - crest * 22.0) * leanUnit * crestStrength * leanScale;
    blur += exp(-(u + 0.4) * (u + 0.4) / 3.24) * 14.0 * leanUnit * crestStrength * leanScale;
    // The rim of the panel stays where it is. Otherwise there would be nothing behind it to show.
    float2 middle = bounds.zw * 0.5;
    float inside = -roundRect(at.xy - middle, middle, leanCorner);
    within *= smoothstep(0.0, 56.0 * leanUnit, inside);
    move *= within;
    blur *= within;
    float shown = smoothstep(0.2, 1.2, length(move) + blur);
    if (shown <= 0.0) {
        discard;
    }
    float2 from = at.xy + move;
    float level = max(log2(max(blur, 0.01) / 5.0), 0.0);
    float4 sum = page(from, level);
    if (blur > 0.5) {
        [loop] for (int i = 1; i <= 16; i++) {
            float a = float(i) * 2.39996;
            sum += page(from + float2(cos(a), sin(a)) * sqrt(float(i) / 16.0) * blur, level);
        }
        sum /= 17.0;
    }
    float split = crest * crestStrength * 2.0 * leanUnit * leanScale * within;
    if (split > 0.05) {
        sum.r = lerp(sum.r, page(from + dir * split, level).r, 0.5);
        sum.b = lerp(sum.b, page(from - dir * split, level).b, 0.5);
    }
    Covered result = { over(sum.rgb, sum.a) * shown, shown.xxxx };
    return result;
}
