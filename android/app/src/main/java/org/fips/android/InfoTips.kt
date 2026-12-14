package org.fips.android

import android.content.Context
import android.graphics.Color
import android.graphics.Rect
import android.graphics.drawable.ColorDrawable
import android.util.TypedValue
import android.view.Gravity
import android.view.LayoutInflater
import android.view.MenuItem
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.PopupWindow
import android.widget.TextView
import androidx.appcompat.widget.Toolbar
import com.google.android.material.materialswitch.MaterialSwitch
import com.google.android.material.textfield.TextInputLayout

/**
 * A setting's explanation behind an (i) beside the setting, shown in a
 * balloon on tap, instead of always under it: Settings reads as a list of
 * options again.
 *
 * The explanation stays in the layout, right after its widget, as a TextView
 * in the style `Widget.Fips.Summary.Info` (hidden, tagged "info"). [attach]
 * finds each one and puts the (i) on the widget before it; the balloon reads
 * the TextView's text when it opens, so code that sets that text (the Nostr
 * discovery cap) keeps working. Call it after the widgets are loaded: a
 * switch disabled by then keeps its explanation showing. A consequence the
 * user must see before switching keeps a short visible `Widget.Fips.Summary`
 * line too (CLAUDE.md, UI conventions).
 */
object InfoTips {
    private const val TAG = "info"

    fun attach(root: View) {
        val found = mutableListOf<TextView>()
        collect(root, found)
        for (info in found) {
            val parent = info.parent as? ViewGroup ?: continue
            when (val anchor = parent.getChildAt(parent.indexOfChild(info) - 1)) {
                is MaterialSwitch -> onSwitch(anchor, info)
                is TextInputLayout ->
                    if (anchor.endIconMode == TextInputLayout.END_ICON_NONE) onField(anchor, info)
                    else beside(anchor, anchor.hint, info) // a dropdown: its end icon is the arrow
                is TextView -> beside(anchor, anchor.text, info) // a button
                // Nothing to put the (i) on: leave the explanation showing.
                else -> info.visibility = View.VISIBLE
            }
        }
    }

    private fun collect(v: View, out: MutableList<TextView>) {
        if (v is TextView && v.tag == TAG) out += v
        if (v is ViewGroup) for (i in 0 until v.childCount) collect(v.getChildAt(i), out)
    }

    /**
     * [label (i) toggle]. The switch stays whole — its label, its whole-row
     * touch target, its disabled look, and code that relabels it — and the
     * (i) sits over a gap widened between label and toggle.
     */
    private fun onSwitch(sw: MaterialSwitch, info: TextView) {
        val ctx = sw.context
        // A switch greyed out on this phone (Bluetooth, the hotspot before
        // Android 10) keeps its explanation showing: it says why.
        if (!sw.isEnabled) info.visibility = View.VISIBLE
        val frame = FrameLayout(ctx)
        replace(sw, frame)
        frame.addView(sw, FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        val button = infoButton(ctx, sw.text, info)
        sw.switchPadding += dp(ctx, BUTTON_WIDTH)
        frame.addView(button, FrameLayout.LayoutParams(
            dp(ctx, BUTTON_WIDTH), dp(ctx, 48), Gravity.END or Gravity.CENTER_VERTICAL))
        // The toggle's width is known only once measured. A translation, not
        // a margin, so moving the button asks for no second layout pass.
        sw.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            val rtl = sw.layoutDirection == View.LAYOUT_DIRECTION_RTL
            val toggle = (if (rtl) sw.compoundPaddingLeft else sw.compoundPaddingRight) - sw.switchPadding
            button.translationX = if (rtl) toggle.toFloat() else -toggle.toFloat()
        }
    }

    /** A text field: the (i) is its end icon. */
    private fun onField(field: TextInputLayout, info: TextView) {
        field.endIconMode = TextInputLayout.END_ICON_CUSTOM
        field.setEndIconDrawable(R.drawable.ic_info)
        field.endIconContentDescription = field.context.getString(R.string.info_about, field.hint)
        field.setEndIconOnClickListener { show(it, info.text) }
        // An error icon would take the end icon's place, and an error is
        // when the explanation is wanted most.
        field.errorIconDrawable = null
    }

    /** [widget (i)], for a dropdown or a button. */
    private fun beside(widget: View, label: CharSequence?, info: TextView) {
        val full = widget.layoutParams.width == ViewGroup.LayoutParams.MATCH_PARENT
        val row = LinearLayout(widget.context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        replace(widget, row)
        row.addView(widget, if (full)
            LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        else LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        row.addView(infoButton(widget.context, label ?: "", info),
            LinearLayout.LayoutParams(dp(widget.context, BUTTON_WIDTH), dp(widget.context, 48)))
    }

    /** Puts [holder] where [v] is, with its margins; [v] is then [holder]'s to add. */
    private fun replace(v: View, holder: ViewGroup) {
        val parent = v.parent as ViewGroup
        val index = parent.indexOfChild(v)
        val lp = v.layoutParams as ViewGroup.MarginLayoutParams
        parent.removeView(v)
        parent.addView(holder, index, ViewGroup.MarginLayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            setMargins(lp.leftMargin, lp.topMargin, lp.rightMargin, lp.bottomMargin)
            marginStart = lp.marginStart
            marginEnd = lp.marginEnd
        })
    }

    private fun infoButton(ctx: Context, label: CharSequence, info: TextView) =
        button(ctx, label) { info.text }

    private fun button(ctx: Context, label: CharSequence, text: () -> CharSequence) =
        ImageButton(ctx).apply {
            setImageResource(R.drawable.ic_info)
            background = TypedValue().let {
                ctx.theme.resolveAttribute(android.R.attr.selectableItemBackgroundBorderless, it, true)
                ctx.getDrawable(it.resourceId)
            }
            contentDescription = ctx.getString(R.string.info_about, label)
            setOnClickListener { show(it, text()) }
        }

    /**
     * A page's introduction behind an (i) in its top bar, instead of a
     * paragraph above everything else: the page opens on what it is for.
     * The (i) is the menu item's own view, so the balloon points at it.
     */
    fun onToolbar(toolbar: Toolbar, text: CharSequence) {
        val ctx = toolbar.context
        val label = toolbar.title ?: ""
        toolbar.menu.add(ctx.getString(R.string.info_about, label)).apply {
            setShowAsAction(MenuItem.SHOW_AS_ACTION_ALWAYS)
            actionView = button(ctx, label) { text }.apply {
                layoutParams = ViewGroup.LayoutParams(dp(ctx, 48), dp(ctx, 48))
            }
        }
    }

    /**
     * The balloon: below [anchor] with its arrow on the anchor's centre, or
     * above it when it fits only there or there is more room there; capped
     * at that room, the text scrolling, when it fits on neither side. It
     * closes on a tap anywhere, on Back, and when the anchor leaves the
     * window (rotation, another tab).
     */
    fun show(anchor: View, text: CharSequence) {
        val ctx = anchor.context
        val content = LayoutInflater.from(ctx).inflate(R.layout.info_balloon, null)
        content.findViewById<TextView>(R.id.balloon_text).text = text
        val up = content.findViewById<View>(R.id.balloon_arrow_up)
        val down = content.findViewById<View>(R.id.balloon_arrow_down)

        // Worked out on the screen, then placed in the window: the popup's
        // position is the window's, which is not the screen's in split screen
        // or a freeform window.
        val root = anchor.rootView
        val window = IntArray(2).also { root.getLocationOnScreen(it) }
        val frame = Rect().also { anchor.getWindowVisibleDisplayFrame(it) }
        frame.intersect(window[0], window[1], window[0] + root.width, window[1] + root.height)
        val at = IntArray(2).also { anchor.getLocationOnScreen(it) }

        val margin = dp(ctx, 12)
        val width = frame.width() - 2 * margin
        content.measure(
            View.MeasureSpec.makeMeasureSpec(width, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED))
        val natural = content.measuredHeight
        // The arrow's tip overlaps the anchor's edge a little, as it is drawn
        // inside the 48 dp touch target, not at its border.
        val overlap = dp(ctx, 6)
        val roomBelow = frame.bottom - (at[1] + anchor.height - overlap)
        val roomAbove = at[1] + overlap - frame.top
        val showBelow = natural <= roomBelow || (natural > roomAbove && roomBelow >= roomAbove)
        val height = minOf(natural, if (showBelow) roomBelow else roomAbove)

        val arrow = if (showBelow) up else down
        (if (showBelow) down else up).visibility = View.GONE
        arrow.visibility = View.VISIBLE
        val inner = width - content.paddingLeft - content.paddingRight
        val arrowWidth = dp(ctx, 16)
        val centre = at[0] + anchor.width / 2 - frame.left - margin - content.paddingLeft
        val fromLeft = (centre - arrowWidth / 2).coerceIn(dp(ctx, 12), inner - arrowWidth - dp(ctx, 12))
        // Measured from the left on the screen; a right-to-left balloon counts
        // its start margin from the right.
        (arrow.layoutParams as LinearLayout.LayoutParams).marginStart =
            if (anchor.layoutDirection == View.LAYOUT_DIRECTION_RTL) inner - arrowWidth - fromLeft
            else fromLeft

        val popup = PopupWindow(content, width,
            if (height < natural) height else ViewGroup.LayoutParams.WRAP_CONTENT, true).apply {
            isOutsideTouchable = true
            setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
            animationStyle = android.R.style.Animation_Dialog
        }
        val detach = object : View.OnAttachStateChangeListener {
            override fun onViewAttachedToWindow(v: View) {}
            override fun onViewDetachedFromWindow(v: View) = popup.dismiss()
        }
        anchor.addOnAttachStateChangeListener(detach)
        popup.setOnDismissListener { anchor.removeOnAttachStateChangeListener(detach) }
        val y = if (showBelow) at[1] + anchor.height - overlap else at[1] + overlap - height
        popup.showAtLocation(root, Gravity.NO_GRAVITY, frame.left + margin - window[0], y - window[1])
    }

    private const val BUTTON_WIDTH = 44

    private fun dp(ctx: Context, v: Int) = (v * ctx.resources.displayMetrics.density).toInt()
}
