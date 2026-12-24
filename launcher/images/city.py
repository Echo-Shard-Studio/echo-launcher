"""The scene behind the sign-in screens. Run it with city.sh."""
import bpy, math, random, sys
from mathutils import Vector
S, OUT, W, H, N = sys.argv[-5], sys.argv[-4], int(sys.argv[-3]), int(sys.argv[-2]), int(sys.argv[-1])
random.seed(4)
bpy.ops.wm.read_factory_settings(use_empty=True)
sc = bpy.context.scene
def lin(h): return tuple(((c/255+.055)/1.055)**2.4 if c/255>.04045 else c/255/12.92 for c in (h>>16&255, h>>8&255, h&255))+(1,)
mats = {}
def mat(name):
    if name in mats: return mats[name]
    m = bpy.data.materials.new(name); m.use_nodes = True; nt = m.node_tree; b = nt.nodes["Principled BSDF"]
    b.inputs["Roughness"].default_value = 1; b.inputs["Specular IOR Level"].default_value = 0
    if name.startswith("#"):
        b.inputs["Base Color"].default_value = lin(int(name[1:], 16))
    else:
        t = nt.nodes.new("ShaderNodeTexImage"); t.image = bpy.data.images.load(f"{S}/tex/{name}.png"); t.interpolation = "Closest"
        nt.links.new(t.outputs["Color"], b.inputs["Base Color"]); nt.links.new(t.outputs["Alpha"], b.inputs["Alpha"])
        if name == "soul_lantern":
            nt.links.new(t.outputs["Color"], b.inputs["Emission Color"]); b.inputs["Emission Strength"].default_value = 4
        if name == "sculk":
            nt.links.new(t.outputs["Color"], b.inputs["Emission Color"]); b.inputs["Emission Strength"].default_value = .12
    mats[name] = m; return m
quads = {}
def quad(m, pts, uv=(0, 0, 1, 1)):
    u0, v0, u1, v1 = uv
    quads.setdefault(m, []).append((pts, ((u0, v0), (u1, v0), (u1, v1), (u0, v1))))
def box(x, y, z, w, d, h, side, top=None, uv=None, faces="nsewtb"):
    top = top or side; X, Y, Z = x+w, y+d, z+h; f = uv or (0, 0, 1, 1)
    for k, m, p in (("s", side, ((x,y,z),(X,y,z),(X,y,Z),(x,y,Z))), ("n", side, ((X,Y,z),(x,Y,z),(x,Y,Z),(X,Y,Z))),
                    ("w", side, ((x,Y,z),(x,y,z),(x,y,Z),(x,Y,Z))), ("e", side, ((X,y,z),(X,Y,z),(X,Y,Z),(X,y,Z))),
                    ("t", top, ((x,y,Z),(X,y,Z),(X,Y,Z),(x,Y,Z))), ("b", top, ((x,Y,z),(X,Y,z),(X,y,z),(x,y,z)))):
        if k in faces: quad(m, p, f)
B = {}
def put(x, y, z, m): B[x, y, z] = m
def pick(*a): return random.choice(a)
brick = lambda: pick("deepslate_bricks", "deepslate_bricks", "deepslate_bricks", "cracked_deepslate_bricks")
tile = lambda: pick("deepslate_tiles", "deepslate_tiles", "cracked_deepslate_tiles")
# Ground: sculk creeping over deepslate.
def noise(x, y): return math.sin(x*.55+1)*math.cos(y*.47)+math.sin(x*.21-y*.33+2)
for x in range(-34, 30):
    for y in range(-24, 22):
        n = noise(x, y); far = max(abs(x)-10, abs(y)-9, 0)
        h = 0 if far < 1 else int(max(0, n*.6+far*.05+random.uniform(-.25, .25)))
        for z in range(-1, h+1): put(x, y, z-1, ("sculk" if n+random.uniform(-.5,.5) > .1 else pick("cobbled_deepslate", "deepslate", "cobbled_deepslate")) if z == h else "deepslate")
# The hill: four square terraces.
for i, r in enumerate((8, 6, 4, 2)):
    for z in (i*2, i*2+1):
        if i == 3 and z % 2: continue
        for x in range(-r, r+1):
            for y in range(-r, r+1):
                e = max(abs(x), abs(y)) == r
                m = "chiseled_deepslate" if e and abs(x) == abs(y) else brick() if e else tile()
                if z % 2 and e: m = "polished_deepslate" if abs(x) != abs(y) else "chiseled_deepslate"
                if e and random.random() < .1: m = "sculk"
                put(x, y, z, m)
TOP = 7
# Stairs up the front, two half steps to a block.
steps, stairs = 14, []
for k in range(steps):
    z = (steps-k)*.5; y = -2.5-(k+1)*.5
    stairs.append((y, z))
for y, z in stairs:
    for x in (-1, 0, 1):
        box(x-.5, y, 0, 1, .5, z, "deepslate_tiles", "polished_deepslate", faces="t")
        zz = z
        quad("deepslate_tiles", ((x-.5,y,z-.5),(x+.5,y,z-.5),(x+.5,y,z),(x-.5,y,z)), (0,.5,1,1))
    for sx in (-2, 2):
        box(sx-.5, y, max(0, z-2), 1, .5, min(z+.5, 2.5), "deepslate_bricks", "polished_deepslate", uv=(0, 0, .5, 1))
# The great frame behind.
def frame(cx, y, w, h):
    for x in range(-w, w+1):
        for z in range(0, h+1):
            if (abs(x) >= w-1 or z >= h-1) and not (abs(x) == w and z == h):
                for d in (0, 1): put(cx+x, y+d, z, "reinforced_deepslate_side")
frame(0, 11, 9, 17)
# Lamps on pillars.
lamps = []
def lamp(x, y, z):
    box(x-.19, y-.19, z, .38, .38, .44, "soul_lantern", uv=(0/16, 7/16, 6/16, 14/16)); box(x-.125, y-.125, z+.44, .25, .25, .12, "#2a4851"); lamps.append((x, y, z+.3))
def pillar(x, y, h, z0=0):
    for z in range(h): put(x, y, z0+z, "chiseled_deepslate" if z == h-1 else "deepslate_bricks")
    lamp(x, y, z0+h)
for x, y, h, z0 in ((-8,-8,2,2),(8,-8,2,2),(-4,-4,1,6),(4,-4,1,6),(-3,-11,2,0),(3,-11,2,0),(-11,-2,2,0),(13,-6,3,0),(-6,6,1,4),(6,6,1,4)):
    pillar(x, y, h, z0)
# Broken walls.
for x, y, h in ((11,-10,2),(12,-10,3),(13,-10,1)):
    for z in range(h): put(x, y, z, brick())
for x, y in ((-6,-11),(6,-12),(10,-3)): put(x, y, 0, "sculk_catalyst_side")
topof = {"deepslate": "deepslate_top", "sculk_catalyst_side": "sculk_catalyst_top", "reinforced_deepslate_side": "reinforced_deepslate_top"}
N6 = dict(s=(0,-1,0), n=(0,1,0), w=(-1,0,0), e=(1,0,0), t=(0,0,1), b=(0,0,-1))
for (x, y, z), m in B.items():
    f = "".join(k for k, (a, b, c) in N6.items() if (x+a, y+b, z+c) not in B)
    if f: box(x-.5, y-.5, z, 1, 1, 1, m, topof.get(m), faces=f)
# Our flag: a waving cloth with the crown.
box(-.12, -.12, TOP, .24, .24, 8, "#9c9d80"); box(-.22, -.22, TOP+8, .44, .44, .3, "#e3e4c9")
CROWN = ["................"]*2+["...e...ee...e...", "...e...ee...e...", "...ee.eeee.ee...", "...eeeeeeeeee...", "...eeeeeeeeee...", "...eeeeeeeeee..."]+["................"]*2
p = .3
for i in range(16):
    for j, line in enumerate(CROWN):
        wy = lambda i: -.05 + math.sin(i*.5)*.32*(i/16)
        c = "#0c6672" if line[i] == "e" else "#e3e4c9"
        x0, x1, z1 = .12+i*p, .12+(i+1)*p, TOP+7.8-j*p
        y0 = round(wy(i)/.06)*.06
        box(x0, y0, z1-p, p, .1, p, c)
def player(x, y, z, rot, skin):
    img = f"skin_{skin}"; u = 1.8/32
    parts = [((-4,-4,24),(8,8,8),(0,0)), ((-4,-2,12),(8,4,12),(16,16)), ((-8,-2,12),(4,4,12),(40,16)), ((4,-2,12),(4,4,12),(32,48)), ((-4,-2,0),(4,4,12),(0,16)), ((0,-2,0),(4,4,12),(16,48))]
    c, s = math.cos(rot), math.sin(rot)
    for o, (w, d, h), (U, V) in parts:
        def P(a, b, e): X, Y = (o[0]+a)*u, (o[1]+b)*u; return (x+X*c-Y*s, y+X*s+Y*c, z+(o[2]+e)*u)
        def R(a, b, ww, hh): return (a/64, 1-(b+hh)/64, (a+ww)/64, 1-b/64)
        quad(img, (P(0,0,0),P(w,0,0),P(w,0,h),P(0,0,h)), R(U+d, V+d, w, h))
        quad(img, (P(w,d,0),P(0,d,0),P(0,d,h),P(w,d,h)), R(U+2*d+w, V+d, w, h))
        quad(img, (P(0,d,0),P(0,0,0),P(0,0,h),P(0,d,h)), R(U, V+d, d, h))
        quad(img, (P(w,0,0),P(w,d,0),P(w,d,h),P(w,0,h)), R(U+d+w, V+d, d, h))
        quad(img, (P(0,0,h),P(w,0,h),P(w,d,h),P(0,d,h)), R(U+d, V, w, d))
player(-.9, -1.4, TOP, -.35, "a"); player(.4, -7.25, 2.5, math.pi+.25, "b"); player(-5.6, -7.1, 2, math.pi-.8, "c")
for m, qs in quads.items():
    me = bpy.data.meshes.new(m); me.from_pydata([v for q, _ in qs for v in q], [], [tuple(range(i*4, i*4+4)) for i in range(len(qs))])
    uv = me.uv_layers.new(); uv.data.foreach_set("uv", [c for _, t in qs for q in t for c in q])
    me.materials.append(mat(m)); o = bpy.data.objects.new(m, me); sc.collection.objects.link(o)
def light(kind, loc, energy, color, size=1, target=None, **k):
    l = bpy.data.lights.new("l", kind); l.energy = energy; l.color = lin(color)[:3]
    if kind == "AREA": l.size = size
    else: l.shadow_soft_size = size
    for a, v in k.items(): setattr(l, a, v)
    o = bpy.data.objects.new("l", l); o.location = loc; sc.collection.objects.link(o)
    if target: o.rotation_euler = (Vector(target)-Vector(loc)).to_track_quat("-Z", "Y").to_euler()
for x, y, z in lamps: light("POINT", (x, y, z+.5), 420, 0x29dfeb, .15)
light("SPOT", (-12, -20, 26), 60000, 0xe3e4c9, 1, (0, -2, 7), spot_size=math.radians(46), spot_blend=.9)
light("AREA", (4, 20, 12), 7000, 0x0fa3a6, 12, (0, 4, 6))
light("AREA", (6, -26, 9), 1500, 0x93a9ac, 8, (0, -6, 2))
w = bpy.data.worlds.new("w"); sc.world = w; w.use_nodes = True
w.node_tree.nodes["Background"].inputs[0].default_value = lin(0x2a4851); w.node_tree.nodes["Background"].inputs[1].default_value = .4
# The camera sees the page colour behind everything.
nt = w.node_tree; lp = nt.nodes.new("ShaderNodeLightPath"); mix = nt.nodes.new("ShaderNodeMixShader"); bg = nt.nodes.new("ShaderNodeBackground")
bg.inputs[0].default_value = lin(0x080f12); nt.links.new(lp.outputs["Is Camera Ray"], mix.inputs[0]); nt.links.new(nt.nodes["Background"].outputs[0], mix.inputs[1]); nt.links.new(bg.outputs[0], mix.inputs[2]); nt.links.new(mix.outputs[0], nt.nodes["World Output"].inputs[0])
cam = bpy.data.cameras.new("c"); co = bpy.data.objects.new("c", cam); sc.collection.objects.link(co); sc.camera = co
co.location = (-6.5, -25, 3.6); co.rotation_euler = (Vector((-.5, 0, 7.6))-co.location).to_track_quat("-Z", "Y").to_euler()
cam.lens = 32; cam.shift_x = -.285
r = sc.render; r.engine = "CYCLES"; r.resolution_x, r.resolution_y = W, H; r.filepath = OUT; r.image_settings.file_format = "PNG"
sc.view_settings.view_transform = "Standard"; sc.cycles.samples = N; sc.cycles.use_denoising = True; sc.cycles.max_bounces = 4
pr = bpy.context.preferences.addons["cycles"].preferences
for t in ("OPTIX", "CUDA"):
    try:
        pr.compute_device_type = t; pr.get_devices()
        g = [d for d in pr.devices if d.type == t]
        if g:
            for d in pr.devices: d.use = d.type == t
            sc.cycles.device = "GPU"; print("GPU", t); break
    except Exception as e: print(e)
bpy.ops.render.render(write_still=True)
