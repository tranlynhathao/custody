"""Renders the demo footage: four Microsoft Rocketbox avatars in a made-up park by a lake, seen
from a body camera. Nobody in it is a real person.

    blender -b --factory-startup --python scripts/footage/render.py -- AVATAR_DIR FRAME_DIR [FRAME]

With FRAME, only that frame is rendered (none if it is 0). FRAME_DIR/faces.json gets where each
person's eyes really are in every frame, so that a detector can be measured against it.
The frames are turned into the video by make.sh.
"""

import json
import math
import random
import sys

import bpy
from bpy_extras.object_utils import world_to_camera_view
from mathutils import Vector

args = sys.argv[sys.argv.index("--") + 1 :]
ASSETS, OUT = args[0], args[1]
ONLY = int(args[2]) if len(args) > 2 else None
FPS, SECONDS, WIDTH, HEIGHT = 30, 8, 854, 480

bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
scene.render.fps = FPS
random.seed(7)


def material(name, color, rough=0.9, image=None, alpha=False):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    nodes, links = m.node_tree.nodes, m.node_tree.links
    shader = nodes["Principled BSDF"]
    shader.inputs["Base Color"].default_value = (*color, 1)
    shader.inputs["Roughness"].default_value = rough
    shader.inputs["Specular IOR Level"].default_value = 0.2
    if image:
        texture = nodes.new("ShaderNodeTexImage")
        texture.image = bpy.data.images.load(f"{ASSETS}/{image}")
        links.new(texture.outputs["Color"], shader.inputs["Base Color"])
        if alpha:
            links.new(texture.outputs["Alpha"], shader.inputs["Alpha"])
    return m


def import_fbx(name):
    before = set(bpy.data.objects)
    bpy.ops.import_scene.fbx(filepath=f"{ASSETS}/{name}")
    return [o for o in bpy.data.objects if o not in before]


def motion(name, offset):
    """The clip's own skeleton, repeating its movement for as long as the video lasts."""
    objects = import_fbx(f"{name}.max.fbx")
    armature = next(o for o in objects if o.type == "ARMATURE")
    action = armature.animation_data.action
    slot = armature.animation_data.action_slot
    first, last = (int(v) for v in action.frame_range)
    for o in objects:
        if o is not armature:
            bpy.data.objects.remove(o)
    armature.animation_data_clear()
    strip = armature.animation_data_create().nla_tracks.new().strips.new(name, 1 - offset, action)
    strip.action_slot = slot
    strip.repeat = (FPS * SECONDS + offset) / (last - first) + 1
    return armature


def person(avatar, code, clip, at, heading, offset=0, walk=0.0):
    """Places an avatar. `heading` is the way it faces, in degrees; 0 looks at the camera.
    `walk` is how far it goes that way during the video, in metres."""
    objects = import_fbx(f"{avatar}.fbx")
    armature = next(o for o in objects if o.type == "ARMATURE")
    for o in objects:
        if o.type != "MESH":
            continue
        for slot in o.material_slots:
            part = slot.material.name.split(".")[0].rsplit("_", 1)[1]
            slot.material = material(
                f"{code}_{part}", (1, 1, 1), 0.75, f"{code}_{part}_color.tga", part == "opacity"
            )
    clip_skeleton = motion(clip, offset)
    holder = bpy.data.objects.new(f"{code}-holder", None)
    scene.collection.objects.link(holder)
    for o in objects:
        if o.parent is None:
            o.parent = holder
    clip_skeleton.parent = holder
    # The two skeletons rest in different poses, so each bone takes the direction the clip's
    # bone has in the world, not the clip's rotation numbers. Of the hips' position only the
    # height is taken: the way across the ground is set below.
    for bone in armature.pose.bones:
        if bone.name not in clip_skeleton.pose.bones:
            continue
        turned = bone.constraints.new("COPY_ROTATION")
        turned.target, turned.subtarget = clip_skeleton, bone.name
        if bone.name == "Bip01 Pelvis":
            moved = bone.constraints.new("COPY_LOCATION")
            moved.target, moved.subtarget = clip_skeleton, bone.name
            moved.use_x = moved.use_y = False
    turn = math.radians(heading)
    holder.rotation_euler.z = turn
    holder.location = (*at, 0)
    if walk:
        way = Vector((math.sin(turn), -math.cos(turn), 0)) * (walk / (FPS * SECONDS - 1))
        for frame in (1, FPS * SECONDS):
            holder.location = Vector((*at, 0)) + way * (frame - 1)
            holder.keyframe_insert("location", frame=frame)
        for curve in holder.animation_data.action.layers[0].strips[0].channelbags[0].fcurves:
            for key in curve.keyframe_points:
                key.interpolation = "LINEAR"
    return armature


def mesh(kind, mat, at, scale=(1, 1, 1), rotation=(0, 0, 0), **options):
    getattr(bpy.ops.mesh, f"primitive_{kind}_add")(location=at, rotation=rotation, **options)
    o = bpy.context.object
    o.scale = scale
    o.data.materials.append(mat)
    return o


def scenery():
    paving = [material(f"paving{i}", c) for i, c in enumerate([(0.23, 0.2, 0.17), (0.27, 0.24, 0.2)])]
    grass = material("grass", (0.05, 0.11, 0.03))
    water = material("water", (0.02, 0.09, 0.12), 0.12)
    iron = material("iron", (0.015, 0.015, 0.018), 0.45)
    wood = material("wood", (0.14, 0.07, 0.03), 0.7)
    stone = material("stone", (0.5, 0.45, 0.36))
    leaves = [material(f"leaves{i}", c) for i, c in enumerate([(0.03, 0.09, 0.02), (0.06, 0.13, 0.03), (0.09, 0.14, 0.02)])]

    mesh("plane", grass, (0, 30, -0.02), (60, 45, 1), size=2)
    for x in range(-9, 9):
        for y in range(-2, 16):
            mesh("plane", paving[(x + y) % 2], (x * 0.8 + 0.4, y * 0.8, 0), (0.39, 0.39, 1), size=2)
    mesh("plane", water, (0, 27, 0.01), (45, 13, 1), size=2)
    # The railing along the lake.
    for i in range(-40, 41):
        mesh("cylinder", iron, (i * 0.3, 13, 0.5), radius=0.018, depth=1.0)
    for z in (1.0, 0.12):
        mesh("cube", iron, (0, 13, z), (12, 0.03, 0.025), size=2)
    # Trees on the far bank and beside the path.
    spots = [(x * 2.3 + random.uniform(-0.8, 0.8), 42 + random.uniform(-2, 2), 1.5) for x in range(-18, 19)]
    spots += [(-8.5, 9, 1.0), (9.5, 11, 1.1), (-10, 4, 0.9)]
    for x, y, s in spots:
        mesh("cylinder", wood, (x, y, 1.2 * s), radius=0.16 * s, depth=2.4 * s)
        for _ in range(5):
            at = (x + random.uniform(-0.7, 0.7) * s, y + random.uniform(-0.6, 0.6), (2.6 + random.uniform(-0.3, 1.0)) * s)
            crown = mesh("ico_sphere", random.choice(leaves), at, radius=random.uniform(0.8, 1.25) * s, subdivisions=3)
            for v in crown.data.vertices:
                v.co *= random.uniform(0.86, 1.14)
    # A colonnade across the water.
    for i in range(9):
        mesh("cylinder", stone, (-6 + i * 0.75, 39.5, 1.6), radius=0.17, depth=3.2)
    mesh("cube", stone, (-3, 39.5, 3.4), (3.5, 0.45, 0.25), size=2)
    mesh("cube", stone, (-3, 39.5, 0.12), (3.7, 0.6, 0.12), size=2)
    # A bench.
    for x in (3.3, 4.7):
        mesh("cube", iron, (x, 7.4, 0.22), (0.04, 0.22, 0.22), size=2)
    mesh("cube", wood, (4.0, 7.4, 0.46), (0.85, 0.24, 0.03), size=2)
    mesh("cube", wood, (4.0, 7.66, 0.78), (0.85, 0.025, 0.14), size=2)


def camera_and_light():
    camera = bpy.data.cameras.new("body")
    camera.sensor_width = 36
    camera.lens = 32
    eye = bpy.data.objects.new("body", camera)
    scene.collection.objects.link(eye)
    scene.camera = eye
    # A body camera moves with its wearer's breathing and steps.
    for frame in range(1, FPS * SECONDS + 1, 3):
        t = frame / FPS
        eye.location = (0.025 * math.sin(2.1 * t), 0, 1.45 + 0.012 * math.sin(9.5 * t))
        eye.rotation_euler = (
            math.radians(88.5 + 0.35 * math.sin(3.3 * t)),
            math.radians(0.5 * math.sin(1.7 * t)),
            math.radians(0.9 * math.sin(1.1 * t)),
        )
        eye.keyframe_insert("location", frame=frame)
        eye.keyframe_insert("rotation_euler", frame=frame)

    label = bpy.data.curves.new("label", "FONT")
    label.body = "UNIT 7  ·  3D SIMULATION  ·  NO REAL PEOPLE"
    label.size = 0.014
    text = bpy.data.objects.new("label", label)
    scene.collection.objects.link(text)
    text.parent = eye
    text.location = (-0.27, -0.148, -0.5)
    white = bpy.data.materials.new("white")
    white.use_nodes = True
    glow = white.node_tree.nodes.new("ShaderNodeEmission")
    white.node_tree.links.new(glow.outputs[0], white.node_tree.nodes["Material Output"].inputs["Surface"])
    label.materials.append(white)

    world = bpy.data.worlds.new("sky")
    scene.world = world
    world.use_nodes = True
    background = world.node_tree.nodes["Background"]
    background.inputs["Color"].default_value = (0.42, 0.57, 0.78, 1)
    background.inputs["Strength"].default_value = 0.75
    sun = bpy.data.lights.new("sun", "SUN")
    sun.energy, sun.color, sun.angle = 3.2, (1.0, 0.93, 0.82), math.radians(3)
    lamp = bpy.data.objects.new("sun", sun)
    scene.collection.objects.link(lamp)
    lamp.rotation_euler = (math.radians(48), math.radians(24), 0)


scenery()
# Someone walking up to the camera, two people talking, and someone crossing further back.
people = {
    "walking towards the camera": person("Male_Adult_01", "m002", "m_walk_neutral", (-0.75, 7.4), 6, walk=4.6),
    "talking, left": person("Female_Adult_01", "f001", "f_gestic_talk_neutral_04", (0.75, 4.1), 42, offset=20),
    "talking, right": person("Male_Adult_08", "m014", "m_gestic_talk_neutral_05", (1.65, 4.3), -48, offset=95),
    "crossing, far away": person("Female_Adult_07", "f007", "f_walk_slow_01", (-5.0, 9.4), 90, offset=7, walk=6.5),
}
camera_and_light()

scene.render.engine = "BLENDER_EEVEE"
scene.render.resolution_x, scene.render.resolution_y = WIDTH, HEIGHT
scene.render.image_settings.file_format = "PNG"
scene.view_settings.view_transform = "Standard"
scene.eevee.taa_render_samples = 24


def face(armature):
    """The point between the eyes, as fractions of the picture from its top left corner."""
    eyes = [armature.pose.bones[f"Bip01 {side}Eye"] for side in "LR"]
    middle = armature.matrix_world @ ((eyes[0].head + eyes[1].head) / 2)
    seen = world_to_camera_view(scene, scene.camera, middle)
    return [round(seen.x, 4), round(1 - seen.y, 4), round(seen.z, 2)]


truth = []
for index, frame in enumerate(range(1, FPS * SECONDS + 1, 2)):  # 15 frames a second
    scene.frame_set(frame)
    truth.append({"t": round(index * 2 / FPS, 3), "faces": {name: face(a) for name, a in people.items()}})
    if ONLY is not None and frame != ONLY:
        continue
    scene.render.filepath = f"{OUT}/{index:04d}.png"
    bpy.ops.render.render(write_still=True)
with open(f"{OUT}/faces.json", "w") as f:
    json.dump(truth, f, separators=(",", ":"))
