package tandoor.example

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import tandoor.example.greeting.greeting
import androidx.compose.ui.res.stringResource

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent { MaterialTheme { Counter() } }
    }
}

@Composable
fun Counter() {
    var n by remember { mutableIntStateOf(0) }
    Column {
        Text(stringResource(R.string.hello))
        Text(greeting(n))
        Button(onClick = { n += 1 }) { Text("More") }
    }
}
