#!/usr/bin/env python3
"""
Discord Bot & Voice Alert Bridge for SCADA Sông Hỏa (Agent 3 Companion)
-----------------------------------------------------------------------
Chức năng:
1. Lắng nghe HTTP POST /speak tại 127.0.0.1:7861 từ DeskDive Song Hoa Agent,
   tự động join Voice Channel "Trực Ca Sông Hỏa" và phát TTS tiếng Việt (edge-tts).
2. Tiếp nhận các lệnh vận hành trên Discord:
   - !status                -> lấy thông số 6 vùng từ DeskDive API
   - !pump <1|2|3> <on|off> -> gửi lệnh bật/tắt bơm cấp 1 (qua HITL/Auto)
   - !set_sv <bar>          -> gửi lệnh chỉnh SV bơm cấp 2
   - !ack                   -> xác nhận sự cố & tắt lặp còi thoại
   - !pause                 -> kích hoạt Kill Switch khẩn cấp

Cài đặt (Windows/Linux):
    pip install "discord.py[voice]" edge-tts aiohttp PyNaCl
    (Cần cài FFmpeg trong PATH để phát âm thanh vào Voice Channel)

Chạy:
    set DISCORD_BOT_TOKEN=your_bot_token_here
    python scripts/discord_voice_bridge.py
"""

import asyncio
import os
import tempfile
from aiohttp import web, ClientSession
import discord
from discord.ext import commands
import edge_tts

SCADA_API = os.environ.get("SCADA_API_URL", "http://127.0.0.1:7860")
BRIDGE_PORT = int(os.environ.get("VOICE_BRIDGE_PORT", "7861"))
BOT_TOKEN = os.environ.get("DISCORD_BOT_TOKEN", "")

intents = discord.Intents.default()
intents.message_content = True
bot = commands.Bot(command_prefix="!", intents=intents)
voice_lock = asyncio.Lock()


async def synthesize_tts(text: str, voice: str) -> str:
    tmp = tempfile.NamedTemporaryFile(delete=False, suffix=".mp3")
    tmp.close()
    communicate = edge_tts.Communicate(text, voice=voice or "vi-VN-HoaiMyNeural")
    await communicate.save(tmp.name)
    return tmp.name


async def handle_speak(request: web.Request) -> web.Response:
    data = await request.json()
    channel_id_raw = str(data.get("voice_channel_id", "")).strip()
    text = str(data.get("text", "")).strip()
    tts_voice = str(data.get("tts_voice", "vi-VN-HoaiMyNeural")).strip()

    if not channel_id_raw.isdigit():
        return web.json_response(
            {"ok": False, "error": "Voice Channel ID không hợp lệ."}, status=400
        )
    channel = bot.get_channel(int(channel_id_raw))
    if not isinstance(channel, discord.VoiceChannel):
        return web.json_response(
            {"ok": False, "error": "Không tìm thấy Voice Channel trên server."},
            status=404,
        )

    async with voice_lock:
        mp3_path = await synthesize_tts(text, tts_voice)
        try:
            vc = channel.guild.voice_client
            if vc is None:
                vc = await channel.connect()
            elif vc.channel != channel:
                await vc.move_to(channel)

            if vc.is_playing():
                vc.stop()

            done = asyncio.Event()
            vc.play(
                discord.FFmpegPCMAudio(mp3_path),
                after=lambda _err: bot.loop.call_soon_threadsafe(done.set),
            )
            await asyncio.wait_for(done.wait(), timeout=30)
        finally:
            try:
                os.remove(mp3_path)
            except OSError:
                pass

    return web.json_response({"ok": True})


@bot.command(name="status")
async def cmd_status(ctx: commands.Context):
    async with ClientSession() as session:
        async with session.get(f"{SCADA_API}/api/state") as resp:
            data = await resp.json()
    t = data["telemetry"]
    msg = (
        f"📊 **SCADA Sông Hỏa** (`{t['timestamp']}`) | Mode: `{data['mode']}`\n"
        f"• Bơm cấp 1: P0101=`{t['pump_p0101']}`, P0102=`{t['pump_p0102']}`, P0103=`{t['pump_p0103']}`\n"
        f"• FM21: `{t['fm21_flow_m3h']}` m³/h | Tổng: `{t['fm21_total_m3']}` m³\n"
        f"• pH51: `{t['ph51']}` | Clo710: `{t['clo710_mg_l']}` mg/L\n"
        f"• Phước Thuận: Áp=`{t['pt_pressure_bar']}` bar | Lưu lượng=`{t['pt_flow_m3h']}` m³/h | Cam=`{t['pt_cam_alive']}`\n"
        f"• Trạm bơm: PS7016=`{t['ps7016_bar']}` bar | SV=`{t['sv_bar']}` bar"
    )
    await ctx.send(msg)


@bot.command(name="pump")
async def cmd_pump(ctx: commands.Context, pump_index: int, action: str):
    turn_on = action.lower() in ("on", "start", "1", "bat")
    payload = {
        "reason": f"Lệnh Discord từ {ctx.author}: {'Bật' if turn_on else 'Tắt'} bơm P010{pump_index}",
        "command": {"kind": "set_pump", "pump_index": pump_index, "turn_on": turn_on},
    }
    async with ClientSession() as session:
        async with session.post(f"{SCADA_API}/api/control/request", json=payload) as resp:
            out = await resp.json()
    await ctx.send(f"Đã gửi yêu cầu bơm P010{pump_index}: `{out['proposal']['status']}`")


@bot.command(name="set_sv")
async def cmd_set_sv(ctx: commands.Context, target_bar: float):
    payload = {
        "reason": f"Lệnh Discord từ {ctx.author}: Đặt SV = {target_bar:.2f} bar",
        "command": {"kind": "set_sv", "target_bar": target_bar},
    }
    async with ClientSession() as session:
        async with session.post(f"{SCADA_API}/api/control/request", json=payload) as resp:
            out = await resp.json()
    await ctx.send(f"Đã gửi yêu cầu đặt SV={target_bar:.2f} bar: `{out['proposal']['status']}`")


@bot.command(name="ack")
async def cmd_ack(ctx: commands.Context):
    async with ClientSession() as session:
        await session.post(f"{SCADA_API}/api/ack")
    await ctx.send(f"✅ {ctx.author.mention} đã xác nhận (`/ack`) — dừng lặp còi thoại.")


@bot.command(name="pause")
async def cmd_pause(ctx: commands.Context):
    async with ClientSession() as session:
        await session.post(f"{SCADA_API}/api/kill-switch")
    await ctx.send("🛑 **KILL SWITCH**: Đã chuyển hệ thống sang chế độ Chỉ giám sát (`monitor`).")


async def start_http_server():
    app = web.Application()
    app.router.add_post("/speak", handle_speak)
    runner = web.AppRunner(app)
    await runner.setup()
    site = web.TCPSite(runner, "127.0.0.1", BRIDGE_PORT)
    await site.start()
    print(f"[VoiceBridge] Listening on http://127.0.0.1:{BRIDGE_PORT}/speak")


@bot.event
async def on_ready():
    print(f"[VoiceBridge] Logged in as {bot.user}")
    bot.loop.create_task(start_http_server())


if __name__ == "__main__":
    if not BOT_TOKEN:
        raise SystemExit("Thiếu biến môi trường DISCORD_BOT_TOKEN.")
    bot.run(BOT_TOKEN)
