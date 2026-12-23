package dev.horizonlab.parity;

import com.google.gson.JsonObject;
import java.io.DataOutputStream;
import java.lang.reflect.Field;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.List;
import net.minecraft.SharedConstants;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.nbt.CompoundTag;
import net.minecraft.nbt.ListTag;
import net.minecraft.nbt.NbtIo;
import net.minecraft.nbt.NbtOps;
import net.minecraft.sounds.SoundEvents;
import net.minecraft.world.level.Level;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.SoundType;
import net.minecraft.world.level.block.state.BlockBehaviour;
import net.minecraft.world.level.block.FarmlandBlock;
import net.minecraft.world.level.block.HayBlock;
import net.minecraft.world.level.block.HoneyBlock;
import net.minecraft.world.level.block.PointedDripstoneBlock;
import net.minecraft.world.level.block.PowderSnowBlock;
import net.minecraft.world.level.block.ShelfMushroomBlock;
import net.minecraft.world.level.block.SlimeBlock;
import net.minecraft.world.level.block.TurtleEggBlock;
import net.minecraft.world.level.block.state.BlockState;

/** Exports vanilla movement coefficients and landing callback bindings from the dedicated server runtime. */
public final class VanillaMovementLandingExporter {
    private static final List<String> PROPERTIES = List.of(
        "friction", "speedFactor", "jumpFactor", "bounceRestitution", "fallDistanceReduction");

    private static String floatBits(float value) {
        return String.format("%08x", Float.floatToIntBits(value));
    }

    private static Field field(Class<?> owner, String name) throws ReflectiveOperationException {
        var field = owner.getDeclaredField(name);
        field.setAccessible(true);
        return field;
    }

    private static void exportMovement(Path directory) throws Exception {
        var fields = new Field[PROPERTIES.size()];
        for (int index = 0; index < fields.length; index++) {
            fields[index] = field(BlockBehaviour.class, PROPERTIES.get(index));
        }

        var states = new ListTag();
        for (var state : Block.BLOCK_STATE_REGISTRY) {
            states.add(BlockState.FULL_CODEC.encodeStart(NbtOps.INSTANCE, state).getOrThrow());
        }
        var definitions = new CompoundTag();
        for (var block : BuiltInRegistries.BLOCK) {
            var values = new CompoundTag();
            for (int index = 0; index < fields.length; index++) {
                values.putFloat(PROPERTIES.get(index), fields[index].getFloat(block));
            }
            values.putBoolean("fenceGate", block instanceof net.minecraft.world.level.block.FenceGateBlock);
            definitions.put(BuiltInRegistries.BLOCK.getKey(block).toString(), values);
        }

        var movement = new CompoundTag();
        movement.putInt("DataVersion", SharedConstants.getCurrentVersion().dataVersion().version());
        movement.put("states", states);
        movement.put("blocks", definitions);
        try (var output = new DataOutputStream(Files.newOutputStream(directory.resolve("movement-properties.nbt")))) {
            NbtIo.write(movement, output);
        }
    }

    private static void exportLanding(Path directory) throws Exception {
        var definitions = new JsonObject();
        var baseBlock = field(FarmlandBlock.class, "baseBlock");
        var soundType = field(BlockBehaviour.class, "soundType");
        for (var block : BuiltInRegistries.BLOCK) {
            var fallOn = block.getClass().getMethod(
                "fallOn", Level.class, BlockState.class,
                net.minecraft.core.BlockPos.class,
                net.minecraft.world.entity.Entity.class, double.class);
            var fallOwner = fallOn.getDeclaringClass();
            if (!List.of(Block.class, HayBlock.class, HoneyBlock.class, SlimeBlock.class,
                    PowderSnowBlock.class, PointedDripstoneBlock.class, FarmlandBlock.class,
                    TurtleEggBlock.class).contains(fallOwner)) {
                throw new IllegalStateException("unhandled vanilla fallOn owner: " + fallOwner.getName());
            }
            var bounceOn = block.getClass().getMethod(
                "bounceOn", Level.class, BlockState.class,
                net.minecraft.core.BlockPos.class,
                net.minecraft.world.entity.Entity.class, double.class);
            var bounceOwner = bounceOn.getDeclaringClass();
            if (bounceOwner != Block.class && bounceOwner != ShelfMushroomBlock.class) {
                throw new IllegalStateException("unhandled vanilla bounceOn owner: " + bounceOwner.getName());
            }

            var entry = new JsonObject();
            entry.addProperty("fall", fallOwner.getSimpleName());
            entry.addProperty("bounce", bounceOwner == ShelfMushroomBlock.class);
            if (fallOwner == FarmlandBlock.class) {
                var base = (Block) baseBlock.get(block);
                entry.addProperty("base", BuiltInRegistries.BLOCK.getKey(base).toString());
            }
            if (fallOwner == HoneyBlock.class) {
                var type = (SoundType) soundType.get(block);
                if (type.getFallSound() != SoundEvents.HONEY_BLOCK_FALL) {
                    throw new IllegalStateException("vanilla honey fall sound differs from expected event");
                }
                entry.addProperty("volume", floatBits(type.getVolume()));
                entry.addProperty("pitch", floatBits(type.getPitch()));
            }
            definitions.add(BuiltInRegistries.BLOCK.getKey(block).toString(), entry);
        }
        Files.writeString(directory.resolve("landing-definitions.json"), definitions.toString());
    }

    public static void main(String[] args) throws Exception {
        if (args.length != 1) {
            throw new IllegalArgumentException("usage: VanillaMovementLandingExporter <output-directory>");
        }
        SharedConstants.tryDetectVersion();
        net.minecraft.server.Bootstrap.bootStrap();
        var directory = Path.of(args[0]);
        Files.createDirectories(directory);
        exportMovement(directory);
        exportLanding(directory);
    }
}
