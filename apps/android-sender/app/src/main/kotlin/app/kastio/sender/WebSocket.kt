// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.DataInputStream
import java.io.EOFException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64

/**
 * The client side of RFC 6455 text messaging, enough for LG's SSAP: one
 * request at a time, small JSON messages. Kept here instead of adding an
 * HTTP library to the app for one socket.
 */
class WebSocket private constructor(
    private val input: DataInputStream,
    private val output: OutputStream,
    private val onClose: Closeable,
) : Closeable {
    class ProtocolException(message: String) : IOException(message)

    /** Sends one text message, masked as the RFC requires of clients. */
    fun sendText(text: String) {
        output.write(encodeClientFrame(OP_TEXT, text.toByteArray(Charsets.UTF_8), random))
        output.flush()
    }

    /** Blocks for the next text message; answers pings on the way. */
    fun receiveText(): String {
        val message = ByteArrayOutputStream()
        while (true) {
            val frame = readFrame(input)
            when (frame.opcode) {
                OP_TEXT, OP_CONTINUATION -> {
                    if (message.size() + frame.payload.size > MAX_MESSAGE_BYTES) throw ProtocolException("message too large")
                    message.write(frame.payload)
                    if (frame.fin) return message.toString(Charsets.UTF_8.name())
                }
                OP_PING -> {
                    output.write(encodeClientFrame(OP_PONG, frame.payload, random))
                    output.flush()
                }
                OP_PONG -> Unit
                OP_CLOSE -> throw EOFException("closed by peer")
                else -> throw ProtocolException("unexpected opcode ${frame.opcode}")
            }
        }
    }

    override fun close() {
        try {
            output.write(encodeClientFrame(OP_CLOSE, ByteArray(0), random))
            output.flush()
        } catch (_: IOException) {
            // Closing anyway.
        } finally {
            onClose.close()
        }
    }

    data class Frame(val fin: Boolean, val opcode: Int, val payload: ByteArray)

    companion object {
        const val OP_CONTINUATION = 0x0
        const val OP_TEXT = 0x1
        const val OP_CLOSE = 0x8
        const val OP_PING = 0x9
        const val OP_PONG = 0xA

        /** listLaunchPoints with icon paths is about 30 KB; leave plenty of room. */
        const val MAX_MESSAGE_BYTES = 4 * 1024 * 1024
        private const val MAX_HANDSHAKE_BYTES = 8 * 1024
        private const val GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
        private val random = SecureRandom()

        /** A socket whose handshake is already done; for tests. */
        internal fun overStreams(input: InputStream, output: OutputStream): WebSocket =
            WebSocket(DataInputStream(input), output) { }

        /** Performs the opening handshake on an already connected stream pair. */
        fun open(input: InputStream, output: OutputStream, hostHeader: String, onClose: Closeable): WebSocket {
            val key = Base64.getEncoder().encodeToString(ByteArray(16).also(random::nextBytes))
            val request = "GET / HTTP/1.1\r\n" +
                "Host: $hostHeader\r\n" +
                "Upgrade: websocket\r\n" +
                "Connection: Upgrade\r\n" +
                "Sec-WebSocket-Key: $key\r\n" +
                "Sec-WebSocket-Version: 13\r\n\r\n"
            output.write(request.toByteArray(Charsets.US_ASCII))
            output.flush()
            checkHandshake(readHead(input), key)
            return WebSocket(DataInputStream(input), output, onClose)
        }

        fun acceptFor(key: String): String = Base64.getEncoder().encodeToString(
            MessageDigest.getInstance("SHA-1").digest((key + GUID).toByteArray(Charsets.US_ASCII)),
        )

        fun checkHandshake(head: String, key: String) {
            val lines = head.split("\r\n")
            if (!lines.first().startsWith("HTTP/1.1 101")) throw ProtocolException("upgrade refused: ${lines.first()}")
            val accept = lines.drop(1).firstNotNullOfOrNull { line ->
                val colon = line.indexOf(':')
                if (colon > 0 && line.substring(0, colon).trim().equals("Sec-WebSocket-Accept", ignoreCase = true)) {
                    line.substring(colon + 1).trim()
                } else {
                    null
                }
            }
            if (accept != acceptFor(key)) throw ProtocolException("bad Sec-WebSocket-Accept")
        }

        /** Reads up to and including the blank line, one byte at a time so no frame bytes are consumed. */
        private fun readHead(input: InputStream): String {
            val head = ByteArrayOutputStream()
            var tail = 0
            while (true) {
                val b = input.read()
                if (b < 0) throw EOFException("closed during handshake")
                head.write(b)
                tail = (tail shl 8) or b
                if (tail == 0x0d0a0d0a) return head.toString(Charsets.US_ASCII.name()).trimEnd()
                if (head.size() > MAX_HANDSHAKE_BYTES) throw ProtocolException("handshake too large")
            }
        }

        fun encodeClientFrame(opcode: Int, payload: ByteArray, random: java.util.Random): ByteArray {
            val out = ByteArrayOutputStream(payload.size + 14)
            out.write(0x80 or opcode)
            when {
                payload.size < 126 -> out.write(0x80 or payload.size)
                payload.size < 65536 -> {
                    out.write(0x80 or 126)
                    out.write(payload.size ushr 8)
                    out.write(payload.size and 0xff)
                }
                else -> {
                    out.write(0x80 or 127)
                    for (shift in 56 downTo 0 step 8) out.write(((payload.size.toLong() ushr shift) and 0xff).toInt())
                }
            }
            val mask = ByteArray(4).also(random::nextBytes)
            out.write(mask)
            for (i in payload.indices) out.write(payload[i].toInt() xor mask[i % 4].toInt())
            return out.toByteArray()
        }

        /** Reads one frame from the server, which must not mask. */
        fun readFrame(input: DataInputStream): Frame {
            val b0 = input.readUnsignedByte()
            val b1 = input.readUnsignedByte()
            if (b1 and 0x80 != 0) throw ProtocolException("server frames must not be masked")
            val length = when (val len = b1 and 0x7f) {
                126 -> input.readUnsignedShort().toLong()
                127 -> input.readLong()
                else -> len.toLong()
            }
            if (length < 0 || length > MAX_MESSAGE_BYTES) throw ProtocolException("frame too large: $length")
            val payload = ByteArray(length.toInt())
            input.readFully(payload)
            return Frame(fin = b0 and 0x80 != 0, opcode = b0 and 0x0f, payload = payload)
        }
    }
}
